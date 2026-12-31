//! ②の結び付けと、端末の承認の依頼

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyEntryOp, PublicKey};
use flequit_sync::{LinkProof, Principal};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set, SqlErr,
    TransactionTrait,
};
use uuid::Uuid;

use super::accounts::{Purpose, linked_principal, put_token, take_token};
use super::entities::{device_request, login_account, session};
use super::notices::Topic;
use super::principals::{insert_key_entries, key_list};
use super::sessions::{device_key, is_approved};
use super::{Session, Store, StoreError, fixed, now_ms};

const LINK_NONCE_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// 承認を待っている端末
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PendingDevice {
    /// その端末のセッションの ID
    pub id: Uuid,
    pub public_key: PublicKey,
    /// その端末が自分の受け取り鍵を公開する項目。承認されるまで、鍵の一覧には入らない
    pub receive_key: KeyEntry,
    pub device_name: String,
    /// UNIX 時刻（ミリ秒）
    pub created_at: i64,
}

impl Store {
    /// ②を結び付けるときに署名してもらう、1 度きりの値
    pub async fn link_nonce(&self, session: &Session) -> Result<[u8; 32], StoreError> {
        let token = put_token(
            &self.db,
            Purpose::Link,
            &session.id.to_string(),
            LINK_NONCE_LIFETIME,
        )
        .await?;
        let bytes = URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|e| StoreError::Corrupt(e.to_string()))?;
        fixed(&bytes)
    }

    /// アカウントと端末に②を結び付ける。`server` は公開 URL、`entries` は端末が知っている鍵の一覧
    ///
    /// まだ②の無いアカウントに結び付けられるのは、その②の有効な端末鍵を持つ端末だけ。2 台目からは
    /// 承認されていない鍵でも結び付くが、承認されるまで置き場は読めない。
    pub async fn link(
        &self,
        session: &Session,
        server: &str,
        nonce: &[u8; 32],
        proof: &LinkProof,
        entries: &[KeyEntry],
    ) -> Result<Session, StoreError> {
        let txn = self.db.begin().await?;
        let refused = || StoreError::Invalid("the proof of the device key does not hold".into());
        let issued_to = take_token(&txn, Purpose::Link, &URL_SAFE_NO_PAD.encode(nonce))
            .await
            .map_err(|error| match error {
                StoreError::BadCredentials => refused(),
                other => other,
            })?;
        if issued_to != session.id.to_string() || !proof.verify(server, nonce) {
            return Err(refused());
        }
        let account = lock_account(&txn, session.account).await?;
        let linked = linked_principal(&account)?;
        if linked.is_some_and(|linked| linked != proof.principal) {
            return Err(StoreError::AlreadyInUse("account"));
        }
        let added =
            !entries.is_empty() && insert_key_entries(&txn, &proof.principal, entries).await? > 0;
        let list = key_list(&txn, &proof.principal).await?;
        if linked.is_none() {
            if !is_approved(&list, &proof.public_key) {
                return Err(StoreError::DeviceNotApproved);
            }
            link_account(&txn, account.id, &proof.principal).await?;
        } else if list
            .key(&proof.public_key.key_id())
            .is_some_and(|key| key.cutoff.is_some())
        {
            // 失効した鍵は承認し直せない。端末が新しい鍵を作る
            return Err(StoreError::Invalid("the device key is revoked".into()));
        }
        session::Entity::update_many()
            .col_expr(
                session::Column::DeviceKey,
                proof.public_key.as_bytes().to_vec().into(),
            )
            .filter(session::Column::Id.eq(session.id))
            .exec(&txn)
            .await?;
        let session = self
            .load(&txn, session.id)
            .await?
            .ok_or(StoreError::BadCredentials)?;
        self.acting_in(session.id)
            .commit(txn, added.then_some(Topic::Person(proof.principal)))
            .await?;
        Ok(session)
    }

    /// 自分の②の鍵の一覧に項目を足す。承認された端末の依頼は片付ける
    ///
    /// 復旧鍵で自分を承認できるよう、承認されていない端末からも受け付ける。項目が正しいかは署名で決まる。
    pub async fn add_own_key_entries(
        &self,
        session: &Session,
        entries: &[KeyEntry],
    ) -> Result<usize, StoreError> {
        let principal = session
            .principal
            .ok_or(StoreError::NotAllowed("no user is linked to the account"))?;
        let txn = self.db.begin().await?;
        let added = insert_key_entries(&txn, &principal, entries).await?;
        let list = key_list(&txn, &principal).await?;
        for pending in requests_of(&txn, session.account).await? {
            if is_approved(&list, &pending.public_key) {
                device_request::Entity::delete_by_id(pending.id)
                    .exec(&txn)
                    .await?;
            }
        }
        let topics = [Topic::Person(principal), Topic::Account(session.account)];
        self.acting_in(session.id)
            .commit(txn, topics.into_iter().filter(|_| added > 0))
            .await?;
        Ok(added)
    }

    /// この端末の承認を頼む。もう一度頼んでも依頼は 1 つ
    ///
    /// `receive_key` は、この端末の端末鍵で署名した、受け取り鍵を公開する項目。
    pub async fn request_approval(
        &self,
        session: &Session,
        receive_key: &KeyEntry,
    ) -> Result<(), StoreError> {
        let (Some(principal), Some(device_key)) = (session.principal, session.device_key) else {
            return Err(StoreError::NotAllowed("no user is linked to the device"));
        };
        if receive_key.user != principal.user
            || !matches!(receive_key.op, KeyEntryOp::Receive { .. })
            || !receive_key.verify(&device_key)
        {
            return Err(StoreError::Invalid(
                "the receive key is not signed by the device".into(),
            ));
        }
        if session.is_approved {
            return Ok(());
        }
        let txn = self.db.begin().await?;
        device_request::Entity::insert(device_request::ActiveModel {
            session_id: Set(session.id),
            receive_key: Set(receive_key.to_json()),
            created_at: Set(now_ms()),
        })
        .on_conflict(
            OnConflict::column(device_request::Column::SessionId)
                .update_column(device_request::Column::ReceiveKey)
                .to_owned(),
        )
        .exec_without_returning(&txn)
        .await?;
        self.acting_in(session.id)
            .commit(txn, [Topic::Account(session.account)])
            .await?;
        Ok(())
    }

    /// 承認を待っている端末。古い順。承認されていない端末には自分の分だけを見せる
    pub async fn pending_devices(
        &self,
        session: &Session,
    ) -> Result<Vec<PendingDevice>, StoreError> {
        let mut requests = requests_of(&self.db, session.account).await?;
        if !session.is_approved {
            requests.retain(|request| request.id == session.id);
        }
        Ok(requests)
    }

    /// 依頼を断るか、自分の依頼を取り下げる
    pub async fn remove_device_request(
        &self,
        session: &Session,
        id: Uuid,
    ) -> Result<(), StoreError> {
        if !session.is_approved && id != session.id {
            return Err(StoreError::DeviceNotApproved);
        }
        if !requests_of(&self.db, session.account)
            .await?
            .iter()
            .any(|request| request.id == id)
        {
            return Err(StoreError::NotFound);
        }
        let txn = self.db.begin().await?;
        device_request::Entity::delete_by_id(id).exec(&txn).await?;
        self.acting_in(session.id)
            .commit(txn, [Topic::Account(session.account)])
            .await?;
        Ok(())
    }
}

/// アカウントへの書き込みを、トランザクションが終わるまで独り占めする（`lock_space` と同じやり方）
pub(super) async fn lock_account(
    txn: &impl ConnectionTrait,
    id: Uuid,
) -> Result<login_account::Model, StoreError> {
    login_account::Entity::update_many()
        .col_expr(
            login_account::Column::CreatedAt,
            Expr::col(login_account::Column::CreatedAt),
        )
        .filter(login_account::Column::Id.eq(id))
        .exec(txn)
        .await?;
    login_account::Entity::find_by_id(id)
        .one(txn)
        .await?
        .ok_or(StoreError::BadCredentials)
}

/// ②の無いアカウントに `person` を結び付ける
pub(super) async fn link_account(
    txn: &impl ConnectionTrait,
    account: Uuid,
    person: &Principal,
) -> Result<(), StoreError> {
    login_account::Entity::update_many()
        .col_expr(login_account::Column::UserId, person.user.0.into())
        .col_expr(login_account::Column::Root, person.root.0.to_vec().into())
        .filter(login_account::Column::Id.eq(account))
        .exec(txn)
        .await
        .map_err(|error| match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => StoreError::AlreadyInUse("user"),
            _ => error.into(),
        })?;
    Ok(())
}

async fn requests_of(
    db: &impl ConnectionTrait,
    account: Uuid,
) -> Result<Vec<PendingDevice>, StoreError> {
    let requests = device_request::Entity::find()
        .filter(
            device_request::Column::SessionId.in_subquery(
                sea_orm::sea_query::Query::select()
                    .column(session::Column::Id)
                    .from(session::Entity)
                    .and_where(session::Column::AccountId.eq(account))
                    .and_where(session::Column::ExpiresAt.gt(now_ms()))
                    .take(),
            ),
        )
        .order_by_asc(device_request::Column::CreatedAt)
        .order_by_asc(device_request::Column::SessionId)
        .all(db)
        .await?;
    let mut pending = Vec::with_capacity(requests.len());
    for request in requests {
        let Some(row) = session::Entity::find_by_id(request.session_id)
            .one(db)
            .await?
        else {
            continue;
        };
        if let Some(public_key) = device_key(&row)? {
            pending.push(PendingDevice {
                id: row.id,
                public_key,
                receive_key: KeyEntry::from_json(&request.receive_key)
                    .map_err(|e| StoreError::Corrupt(e.to_string()))?,
                device_name: row.device_name,
                created_at: request.created_at,
            });
        }
    }
    Ok(pending)
}
