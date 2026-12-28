//! ブラウザからの書き込みと、そのためにサーバへ委ねられた鍵
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「書く」「サーバに委ねる鍵」

use std::collections::BTreeMap;

use automerge::Change;
use flequit_infrastructure_automerge::signatures::{KeyList, KeyRole, PublicKey, SecretKey};
use flequit_sync::{ContentMode, Principal, SpaceId};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set, TransactionTrait};
use uuid::Uuid;

use super::entities::{web_key, web_write};
use super::items::{Intake, RejectReason};
use super::notices::Topic;
use super::principals::{key_list, lock_principal};
use super::{Store, StoreError, fixed, now_ms};

/// 済んだ書き込みを覚えておく時間（ミリ秒）。これより後に送り直されることは無いとみなす
const WRITES_KEPT: i64 = 30 * 24 * 60 * 60 * 1000;

/// 利用者に代わって変更に署名する鍵の、公開してよい所
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WebKey {
    pub public_key: PublicKey,
    pub is_approved: bool,
}

impl Store {
    /// `actor` の鍵。無いか、失効していれば新しく作る。使えるのは、`actor` が鍵の一覧で認めてから
    pub async fn web_key(&self, actor: &Principal) -> Result<WebKey, StoreError> {
        self.readable_only().await?;
        let txn = self.db.begin().await?;
        if !lock_principal(&txn, actor).await? {
            return Err(StoreError::NotFound);
        }
        let list = key_list(&txn, actor).await?;
        let kept = self
            .web_secret(&txn, actor)
            .await?
            .filter(|secret| !is_revoked(&list, secret));
        let secret = match kept {
            Some(secret) => secret,
            None => {
                let made = SecretKey::generate();
                web_key::Entity::delete_by_id((actor.user.0, actor.root.0.to_vec()))
                    .exec(&txn)
                    .await?;
                web_key::Entity::insert(web_key::ActiveModel {
                    user_id: Set(actor.user.0),
                    root: Set(actor.root.0.to_vec()),
                    secret: Set(self.key.encrypt(&key_context(actor), &made.to_bytes())?),
                    created_at: Set(now_ms()),
                })
                .exec_without_returning(&txn)
                .await?;
                made
            }
        };
        txn.commit().await?;
        Ok(WebKey {
            public_key: secret.public_key(),
            is_approved: is_delegated(&list, &secret),
        })
    }

    /// 前に済ませた書き込み `id` の、文書ごとに書いた変更（[`Self::write_from_web`] の結果）
    pub async fn written_from_web(
        &self,
        actor: &Principal,
        id: Uuid,
        digest: &[u8; 32],
    ) -> Result<Option<Vec<Option<String>>>, StoreError> {
        done_before(&self.db, actor, id, digest).await
    }

    /// `changes` に委ねられた鍵で署名し、荷として足す。1 つでも預かれなければ、何も足さない
    ///
    /// 結果は、変更ごとのハッシュ（16 進）。何も変わらない文書は `None`。同じ `id` をもう一度渡すと、書かずに
    /// 前の結果を返す。`digest` は要求のハッシュで、違う要求に同じ `id` を使っていないかを見る。
    pub async fn write_from_web(
        &self,
        actor: &Principal,
        id: Uuid,
        digest: &[u8; 32],
        changes: &[(SpaceId, Option<Change>)],
    ) -> Result<Vec<Option<String>>, StoreError> {
        let written: Vec<Option<String>> = changes
            .iter()
            .map(|(_, change)| Some(hex::encode(change.as_ref()?.hash().0)))
            .collect();
        // どの要求も同じ順にロックし、待ち合って止まらないようにする
        let ordered: BTreeMap<Uuid, &Change> = changes
            .iter()
            .filter_map(|(space, change)| Some((space.0, change.as_ref()?)))
            .collect();
        if ordered.is_empty() {
            return Ok(written);
        }
        let txn = self.db.begin().await?;
        // 鍵の失効とも並ばないよう、置き場より先に押さえる
        if !lock_principal(&txn, actor).await? {
            return Err(StoreError::NotFound);
        }
        if let Some(before) = done_before(&txn, actor, id, digest).await? {
            return Ok(before);
        }
        let list = key_list(&txn, actor).await?;
        let secret = self
            .web_secret(&txn, actor)
            .await?
            .filter(|secret| is_delegated(&list, secret))
            .ok_or(StoreError::NotDelegated)?;
        for (space, change) in &ordered {
            let mut intake = Intake::open(&txn, &self.key, SpaceId(*space), actor).await?;
            match intake.sign_and_store(&secret, change).await? {
                None => intake.finish().await?,
                Some(RejectReason::NotAWriter) => return Err(StoreError::NotAWriter),
                Some(RejectReason::WrongMode) => return Err(StoreError::OtherMode),
                Some(reason) => return Err(StoreError::Invalid(format!("change: {reason:?}"))),
            }
        }
        web_write::Entity::delete_many()
            .filter(web_write::Column::UserId.eq(actor.user.0))
            .filter(web_write::Column::Root.eq(actor.root.0.to_vec()))
            .filter(web_write::Column::CreatedAt.lt(now_ms().saturating_sub(WRITES_KEPT)))
            .exec(&txn)
            .await?;
        web_write::Entity::insert(web_write::ActiveModel {
            user_id: Set(actor.user.0),
            root: Set(actor.root.0.to_vec()),
            id: Set(id),
            digest: Set(digest.to_vec()),
            changes: Set(
                serde_json::to_string(&written).map_err(|e| StoreError::Corrupt(e.to_string()))?
            ),
            created_at: Set(now_ms()),
        })
        .exec_without_returning(&txn)
        .await?;
        let topics: Vec<Topic> = ordered
            .keys()
            .map(|space| Topic::Space(SpaceId(*space)))
            .collect();
        self.commit(txn, topics).await?;
        Ok(written)
    }

    /// 中身を読めない方式では、Web を使えない
    pub async fn readable_only(&self) -> Result<(), StoreError> {
        match self.content().await?.content {
            ContentMode::Readable => Ok(()),
            ContentMode::Sealed => Err(StoreError::OtherMode),
        }
    }

    /// 委ねられた鍵をすべて消す。次に使うときは、新しい鍵を認めてもらう
    pub(super) async fn forget_web_keys(&self) -> Result<(), StoreError> {
        web_key::Entity::delete_many().exec(&self.db).await?;
        web_write::Entity::delete_many().exec(&self.db).await?;
        Ok(())
    }

    async fn web_secret(
        &self,
        db: &impl ConnectionTrait,
        actor: &Principal,
    ) -> Result<Option<SecretKey>, StoreError> {
        let row = web_key::Entity::find_by_id((actor.user.0, actor.root.0.to_vec()))
            .one(db)
            .await?;
        row.map(|row| {
            let bytes = self.key.decrypt(&key_context(actor), &row.secret)?;
            Ok(SecretKey::from_bytes(&fixed(&bytes)?))
        })
        .transpose()
    }
}

async fn done_before(
    db: &impl ConnectionTrait,
    actor: &Principal,
    id: Uuid,
    digest: &[u8; 32],
) -> Result<Option<Vec<Option<String>>>, StoreError> {
    let Some(row) = web_write::Entity::find_by_id((actor.user.0, actor.root.0.to_vec(), id))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    if row.digest != digest {
        return Err(StoreError::Invalid(
            "another change was sent with this id".into(),
        ));
    }
    serde_json::from_str(&row.changes)
        .map(Some)
        .map_err(|e| StoreError::Corrupt(e.to_string()))
}

fn is_delegated(list: &KeyList, secret: &SecretKey) -> bool {
    list.key(&secret.key_id())
        .is_some_and(|key| key.role == KeyRole::Server && key.cutoff.is_none())
}

fn is_revoked(list: &KeyList, secret: &SecretKey) -> bool {
    list.key(&secret.key_id())
        .is_some_and(|key| key.cutoff.is_some())
}

/// 暗号化した鍵を結び付ける相手。行を入れ替えると復号できない
fn key_context(actor: &Principal) -> Vec<u8> {
    let mut context = b"flequit/web-key/v1\0".to_vec();
    context.extend_from_slice(actor.user.0.as_bytes());
    context.extend_from_slice(&actor.root.0);
    context
}
