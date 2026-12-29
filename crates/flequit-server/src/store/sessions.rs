//! ログイン中の端末と、リフレッシュトークン

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::{KeyList, KeyRole, PublicKey};
use flequit_sync::Principal;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
    TransactionTrait,
};
use uuid::Uuid;

use super::accounts::{Purpose, linked_principal, millis, take_token};
use super::browsers::{WAITING_LIFETIME, new_confirmation_code};
use super::entities::{
    login_account, login_attempt, one_time_token, passkey, refresh_token, session,
};
use super::notices::Topic;
use super::principals::key_list;
use super::{AuthorizationGrant, Store, StoreError, fixed, now_ms};
use crate::secret::{random_token, token_hash};

/// リフレッシュトークンの有効期間。使うたびに延びる
pub const REFRESH_TOKEN_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// ログインの失敗の数を忘れるまで
const ATTEMPT_MEMORY: Duration = Duration::from_secs(24 * 60 * 60);

/// 発行したトークン。アクセストークンは、これを受け取った側が作る
#[derive(Clone, Debug)]
pub struct IssuedTokens {
    pub session: Session,
    pub refresh_token: String,
}

/// 認可コードを換えるもの。ほかのもののコードは換えられない
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Client {
    /// アプリの端末
    App,
    /// サーバが配る画面を開いたブラウザ
    Browser,
}

/// 要求してきた端末かブラウザ
#[derive(Clone, Debug)]
pub struct Session {
    pub id: Uuid,
    pub account: Uuid,
    pub device_id: Uuid,
    /// アカウントに結び付いた②
    pub principal: Option<Principal>,
    /// この端末が持つと確かめた端末鍵
    pub device_key: Option<PublicKey>,
    /// 端末鍵を持たず、サーバの組み立てた中身だけを読み書きする
    pub is_browser: bool,
    /// 中身を読み書きできる。端末では、端末鍵が②の鍵の一覧で有効なこと。ブラウザでは、承認されていて、
    /// 代わりに署名する鍵をサーバに委ねてあること
    pub is_approved: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SessionSummary {
    pub id: Uuid,
    pub device_id: Uuid,
    pub device_name: String,
    pub is_browser: bool,
    /// UNIX 時刻（ミリ秒）
    pub last_used_at: i64,
}

impl Store {
    /// 認可コードを、端末のセッションに換える。同じ端末の前のセッションは終わる
    pub async fn redeem_authorization_code(
        &self,
        code: &str,
        code_verifier: &str,
        client: Client,
    ) -> Result<IssuedTokens, StoreError> {
        let txn = self.db.begin().await?;
        let payload = take_token(&txn, Purpose::AuthorizationCode, code).await?;
        let grant: AuthorizationGrant = serde_json::from_str(&payload)
            .map_err(|e| StoreError::Corrupt(format!("authorization grant: {e}")))?;
        let is_theirs = grant.is_browser == (client == Client::Browser);
        if !is_theirs || URL_SAFE_NO_PAD.encode(token_hash(code_verifier)) != grant.code_challenge {
            // コードは使い切る。横取りした人が検証値を試し続けられないようにする
            txn.commit().await?;
            return Err(StoreError::BadCredentials);
        }
        let replaced = session::Entity::delete_many()
            .filter(session::Column::AccountId.eq(grant.account))
            .filter(session::Column::DeviceId.eq(grant.device_id))
            .exec(&txn)
            .await?;
        let now = now_ms();
        let id = Uuid::new_v4();
        let is_approved = match grant.passkey {
            Some(passkey) if grant.is_browser => passkey::Entity::find_by_id(passkey)
                .one(&txn)
                .await?
                .is_some_and(|passkey| passkey.approves_browsers),
            _ => false,
        };
        let lifetime = match grant.is_browser && !is_approved {
            true => WAITING_LIFETIME,
            false => REFRESH_TOKEN_LIFETIME,
        };
        session::Entity::insert(session::ActiveModel {
            id: Set(id),
            account_id: Set(grant.account),
            device_id: Set(grant.device_id),
            device_name: Set(grant.device_name),
            device_key: Set(None),
            created_at: Set(now),
            last_used_at: Set(now),
            expires_at: Set(now + millis(lifetime)),
            is_browser: Set(grant.is_browser),
            browser_code: Set(grant.is_browser.then(new_confirmation_code)),
            approved_at: Set(is_approved.then_some(now)),
            passkey_id: Set(grant.passkey),
        })
        .exec_without_returning(&txn)
        .await?;
        let issued = self.issue(&txn, id).await?;
        // 承認を待つブラウザは、承認できる端末に知らせる
        let is_news = replaced.rows_affected > 0 || grant.is_browser;
        self.commit(txn, is_news.then_some(Topic::Account(grant.account)))
            .await?;
        Ok(issued)
    }

    /// リフレッシュトークンを新しいものと交換する。交換済みのものなら盗まれたとみなし、セッションを終わらせる
    pub async fn refresh(&self, token: &str) -> Result<IssuedTokens, StoreError> {
        let hash = token_hash(token);
        let txn = self.db.begin().await?;
        let marked = refresh_token::Entity::update_many()
            .col_expr(refresh_token::Column::IsUsed, true.into())
            .filter(refresh_token::Column::Hash.eq(hash.clone()))
            .filter(refresh_token::Column::IsUsed.eq(false))
            .exec(&txn)
            .await?;
        let row = refresh_token::Entity::find_by_id(hash)
            .one(&txn)
            .await?
            .ok_or(StoreError::BadCredentials)?;
        if marked.rows_affected == 0 {
            self.end(txn, row.session_id).await?;
            return Err(StoreError::TokenReused);
        }
        let now = now_ms();
        // ブラウザのものは `renew_browser` だけが受け取る
        let extended = session::Entity::update_many()
            .col_expr(session::Column::LastUsedAt, now.into())
            .col_expr(
                session::Column::ExpiresAt,
                (now + millis(REFRESH_TOKEN_LIFETIME)).into(),
            )
            .filter(session::Column::Id.eq(row.session_id))
            .filter(session::Column::ExpiresAt.gt(now))
            .filter(session::Column::IsBrowser.eq(false))
            .exec(&txn)
            .await?;
        if extended.rows_affected == 0 {
            return Err(StoreError::BadCredentials);
        }
        let issued = self.issue(&txn, row.session_id).await?;
        txn.commit().await?;
        Ok(issued)
    }

    /// サインアウト。知らないトークンでも成功する（結果は同じなので）
    pub async fn revoke(&self, refresh_token: &str) -> Result<(), StoreError> {
        let row = refresh_token::Entity::find_by_id(token_hash(refresh_token))
            .one(&self.db)
            .await?;
        if let Some(row) = row {
            self.end(self.db.begin().await?, row.session_id).await?;
        }
        Ok(())
    }

    /// セッションを終わらせ、開いたままの通知を閉じる
    async fn end(&self, txn: DatabaseTransaction, id: Uuid) -> Result<(), StoreError> {
        let row = session::Entity::find_by_id(id).one(&txn).await?;
        session::Entity::delete_by_id(id).exec(&txn).await?;
        self.commit(txn, row.map(|row| Topic::Account(row.account_id)))
            .await
    }

    /// 続いているセッション。サインアウトや期限切れなら `None`
    pub async fn session(&self, id: Uuid) -> Result<Option<Session>, StoreError> {
        self.load(&self.db, id).await
    }

    /// アカウントにログイン中の端末。最近使った順
    pub async fn sessions(&self, account: Uuid) -> Result<Vec<SessionSummary>, StoreError> {
        Ok(session::Entity::find()
            .filter(session::Column::AccountId.eq(account))
            .filter(session::Column::ExpiresAt.gt(now_ms()))
            .order_by_desc(session::Column::LastUsedAt)
            .order_by_asc(session::Column::Id)
            .all(&self.db)
            .await?
            .into_iter()
            .map(|row| SessionSummary {
                id: row.id,
                device_id: row.device_id,
                device_name: row.device_name,
                is_browser: row.is_browser,
                last_used_at: row.last_used_at,
            })
            .collect())
    }

    /// アカウントの端末 1 つをサインアウトさせる
    pub async fn end_session(&self, account: Uuid, id: Uuid) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        let ended = session::Entity::delete_many()
            .filter(session::Column::AccountId.eq(account))
            .filter(session::Column::Id.eq(id))
            .exec(&txn)
            .await?;
        if ended.rows_affected == 0 {
            return Err(StoreError::NotFound);
        }
        self.commit(txn, [Topic::Account(account)]).await
    }

    /// 期限の切れたものを消す
    pub async fn purge_expired(&self) -> Result<(), StoreError> {
        let now = now_ms();
        one_time_token::Entity::delete_many()
            .filter(one_time_token::Column::ExpiresAt.lte(now))
            .exec(&self.db)
            .await?;
        session::Entity::delete_many()
            .filter(session::Column::ExpiresAt.lte(now))
            .exec(&self.db)
            .await?;
        refresh_token::Entity::delete_many()
            .filter(refresh_token::Column::IsUsed.eq(true))
            .filter(refresh_token::Column::CreatedAt.lte(now - millis(REFRESH_TOKEN_LIFETIME)))
            .exec(&self.db)
            .await?;
        login_attempt::Entity::delete_many()
            .filter(login_attempt::Column::BlockedUntil.lte(now - millis(ATTEMPT_MEMORY)))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    async fn issue(
        &self,
        txn: &impl ConnectionTrait,
        id: Uuid,
    ) -> Result<IssuedTokens, StoreError> {
        let token = random_token();
        refresh_token::Entity::insert(refresh_token::ActiveModel {
            hash: Set(token_hash(&token)),
            session_id: Set(id),
            is_used: Set(false),
            created_at: Set(now_ms()),
        })
        .exec_without_returning(txn)
        .await?;
        Ok(IssuedTokens {
            session: self
                .load(txn, id)
                .await?
                .ok_or(StoreError::BadCredentials)?,
            refresh_token: token,
        })
    }

    pub(super) async fn load(
        &self,
        db: &impl ConnectionTrait,
        id: Uuid,
    ) -> Result<Option<Session>, StoreError> {
        let Some(row) = session::Entity::find_by_id(id)
            .one(db)
            .await?
            .filter(|row| row.expires_at > now_ms())
        else {
            return Ok(None);
        };
        let Some(account) = login_account::Entity::find_by_id(row.account_id)
            .one(db)
            .await?
        else {
            return Ok(None);
        };
        let principal = linked_principal(&account)?;
        let device_key = device_key(&row)?;
        let is_approved = match (&principal, &device_key) {
            (Some(principal), None) if row.is_browser && row.approved_at.is_some() => {
                self.may_write_for(db, principal).await?
            }
            (Some(principal), Some(key)) if !row.is_browser => {
                is_approved(&key_list(db, principal).await?, key)
            }
            _ => false,
        };
        Ok(Some(Session {
            id: row.id,
            account: row.account_id,
            device_id: row.device_id,
            principal,
            device_key,
            is_browser: row.is_browser,
            is_approved,
        }))
    }
}

pub(super) fn device_key(row: &session::Model) -> Result<Option<PublicKey>, StoreError> {
    row.device_key
        .as_deref()
        .map(|key| {
            PublicKey::from_bytes(&fixed(key)?).map_err(|e| StoreError::Corrupt(e.to_string()))
        })
        .transpose()
}

/// 失効していない端末鍵として一覧にある
pub(super) fn is_approved(list: &KeyList, key: &PublicKey) -> bool {
    list.key(&key.key_id())
        .is_some_and(|key| key.role == KeyRole::Device && key.cutoff.is_none())
}
