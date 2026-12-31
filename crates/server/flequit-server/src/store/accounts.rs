//! ログイン手段（メールアドレスとパスワード）と、1 度だけ使える値

use std::time::Duration;

use flequit_infrastructure_automerge::signatures::KeyId;
use flequit_model::types::id_types::UserId;
use flequit_sync::Principal;
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set, SqlErr, TransactionTrait,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::entities::{login_account, login_attempt, one_time_token, session};
use super::notices::Topic;
use super::{Store, StoreError, fixed, now_ms};
use crate::secret::{random_token, token_hash};

const INVITE_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const PASSWORD_RESET_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const AUTHORIZATION_CODE_LIFETIME: Duration = Duration::from_secs(2 * 60);

/// 続けて失敗してよい回数。これに達すると、次を受け付けるまで待たせる
const FREE_ATTEMPTS: i64 = 5;
const FIRST_DELAY: Duration = Duration::from_secs(30);
const LONGEST_DELAY: Duration = Duration::from_secs(15 * 60);

/// 短い間だけ使える値の使い道。[`Purpose::AccountPage`] のほかは 1 度しか使えない
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purpose {
    Invite,
    PasswordReset,
    AuthorizationCode,
    Link,
    /// 外部の ID プロバイダへ送り出したログイン（`state`）
    ExternalLogin,
    /// 外部の ID プロバイダで確かめ終えて、アカウントを作るかを尋ねている人
    NewAccount,
    /// パスキーで確かめる値（challenge）
    Passkey,
    /// アカウントのページ。直前にログインし直した人だけが開ける
    AccountPage,
    /// 復旧鍵でブラウザを承認するときに署名する値
    BrowserRecovery,
    /// ブラウザだけで始めるときに署名する値。委ねてもらう鍵を付けておく
    WebStart,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::Invite => "invite",
            Self::PasswordReset => "password_reset",
            Self::AuthorizationCode => "authorization_code",
            Self::Link => "link",
            Self::ExternalLogin => "external_login",
            Self::NewAccount => "new_account",
            Self::Passkey => "passkey",
            Self::AccountPage => "account_page",
            Self::BrowserRecovery => "browser_recovery",
            Self::WebStart => "web_start",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LoginAccount {
    pub id: Uuid,
    pub password_hash: String,
}

/// ログイン画面を通った端末へ渡す認可コードの中身
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthorizationGrant {
    pub account: Uuid,
    /// PKCE の `code_challenge`（S256）
    pub code_challenge: String,
    pub device_id: Uuid,
    pub device_name: String,
    /// 画面をブラウザで使うためのログイン。アプリの端末とは、換え方も、できることも違う
    #[serde(default)]
    pub is_browser: bool,
    /// ログインに使ったパスキー
    #[serde(default)]
    pub passkey: Option<Uuid>,
}

/// 照合に使う形のメールアドレス。形が明らかに違えば `None`
pub fn normalize_email(email: &str) -> Option<String> {
    let email = email.trim().to_lowercase();
    let (name, domain) = email.rsplit_once('@')?;
    let is_plausible = !name.is_empty()
        && !domain.is_empty()
        && email.len() <= 254
        && !email.chars().any(|c| c.is_whitespace() || c.is_control());
    is_plausible.then_some(email)
}

impl Store {
    /// 登録の招待を作る。7 日の間に 1 度だけ使える
    pub async fn create_invite(&self) -> Result<String, StoreError> {
        put_token(&self.db, Purpose::Invite, "", INVITE_LIFETIME).await
    }

    /// アカウントを作る。`invite` を渡すと、同じトランザクションでその招待を使う
    pub async fn register(
        &self,
        email: &str,
        password_hash: &str,
        invite: Option<&str>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::new_v4();
        let txn = self.db.begin().await?;
        if let Some(invite) = invite {
            take_token(&txn, Purpose::Invite, invite).await?;
        }
        login_account::Entity::insert(login_account::ActiveModel {
            id: Set(id),
            email: Set(Some(email.into())),
            password_hash: Set(Some(password_hash.into())),
            user_id: Set(None),
            root: Set(None),
            created_at: Set(now_ms()),
        })
        .exec_without_returning(&txn)
        .await
        .map_err(|error| match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => StoreError::AlreadyInUse("email"),
            _ => error.into(),
        })?;
        txn.commit().await?;
        Ok(id)
    }

    pub async fn login_account(&self, email: &str) -> Result<Option<LoginAccount>, StoreError> {
        Ok(login_account::Entity::find()
            .filter(login_account::Column::Email.eq(email))
            .one(&self.db)
            .await?
            .and_then(|row| {
                Some(LoginAccount {
                    id: row.id,
                    password_hash: row.password_hash?,
                })
            }))
    }

    /// パスワードを確かめる前に呼ぶ。先に 1 回の失敗として数え、合っていたら [`Self::clear_attempts`] で消す
    ///
    /// 後から数えると、同時に多数を試したときに上限を超えられる。登録の無いアドレスも同じに数え、
    /// 待たされるかどうかで登録の有無が分からないようにする。
    pub async fn begin_attempt(&self, email: &str) -> Result<(), StoreError> {
        let hash = token_hash(email);
        let now = now_ms();
        let txn = self.db.begin().await?;
        login_attempt::Entity::insert(login_attempt::ActiveModel {
            email_hash: Set(hash.clone()),
            failures: Set(0),
            blocked_until: Set(now),
        })
        .on_conflict_do_nothing_on([login_attempt::Column::EmailHash])
        .exec_without_returning(&txn)
        .await?;
        let counted = login_attempt::Entity::update_many()
            .col_expr(
                login_attempt::Column::Failures,
                Expr::col(login_attempt::Column::Failures).add(1),
            )
            .filter(login_attempt::Column::EmailHash.eq(hash.clone()))
            .filter(login_attempt::Column::BlockedUntil.lte(now))
            .exec(&txn)
            .await?;
        let row = login_attempt::Entity::find_by_id(hash.clone())
            .one(&txn)
            .await?
            .ok_or_else(|| StoreError::Corrupt("the login attempt is missing".into()))?;
        if counted.rows_affected == 0 {
            let wait = u64::try_from(row.blocked_until - now).unwrap_or(0);
            return Err(StoreError::TooManyAttempts(Duration::from_millis(wait)));
        }
        login_attempt::Entity::update_many()
            .col_expr(
                login_attempt::Column::BlockedUntil,
                (now + millis(delay_after(row.failures))).into(),
            )
            .filter(login_attempt::Column::EmailHash.eq(hash))
            .exec(&txn)
            .await?;
        txn.commit().await?;
        Ok(())
    }

    pub async fn clear_attempts(&self, email: &str) -> Result<(), StoreError> {
        login_attempt::Entity::delete_by_id(token_hash(email))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    /// パスワードの再設定に 1 日の間に 1 度だけ使える値を作る。登録が無ければ `NotFound`
    pub async fn create_password_reset(&self, email: &str) -> Result<String, StoreError> {
        let account = self
            .login_account(email)
            .await?
            .ok_or(StoreError::NotFound)?;
        put_token(
            &self.db,
            Purpose::PasswordReset,
            &account.id.to_string(),
            PASSWORD_RESET_LIFETIME,
        )
        .await
    }

    /// パスワードを変え、すべての端末をサインアウトさせる
    pub async fn reset_password(&self, token: &str, password_hash: &str) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        let account = take_token(&txn, Purpose::PasswordReset, token).await?;
        let account = Uuid::parse_str(&account)
            .map_err(|_| StoreError::Corrupt("a password reset names no account".into()))?;
        login_account::Entity::update_many()
            .col_expr(login_account::Column::PasswordHash, password_hash.into())
            .filter(login_account::Column::Id.eq(account))
            .exec(&txn)
            .await?;
        session::Entity::delete_many()
            .filter(session::Column::AccountId.eq(account))
            .exec(&txn)
            .await?;
        close_account_pages(&txn, account).await?;
        let email = login_account::Entity::find_by_id(account)
            .one(&txn)
            .await?
            .ok_or(StoreError::BadCredentials)?
            .email
            // URL を出した後で、パスワードでのログインを外していた
            .ok_or(StoreError::BadCredentials)?;
        login_attempt::Entity::delete_by_id(token_hash(&email))
            .exec(&txn)
            .await?;
        self.commit(txn, [Topic::Account(account)]).await?;
        Ok(())
    }

    /// ログインを終えた端末へ渡す認可コード。2 分の間に 1 度だけ使える
    pub async fn create_authorization_code(
        &self,
        grant: &AuthorizationGrant,
    ) -> Result<String, StoreError> {
        let payload = serde_json::to_string(grant)
            .map_err(|e| StoreError::Invalid(format!("authorization grant: {e}")))?;
        put_token(
            &self.db,
            Purpose::AuthorizationCode,
            &payload,
            AUTHORIZATION_CODE_LIFETIME,
        )
        .await
    }
}

impl Store {
    /// `value` を預かり、`lifetime` の間だけ引き換えられる値を返す
    pub async fn hand_out(
        &self,
        purpose: Purpose,
        value: &impl Serialize,
        lifetime: Duration,
    ) -> Result<String, StoreError> {
        let payload = serde_json::to_string(value)
            .map_err(|e| StoreError::Invalid(format!("{}: {e}", purpose.as_str())))?;
        put_token(&self.db, purpose, &payload, lifetime).await
    }

    /// 預けたものを受け取る。2 度目は受け取れない
    pub async fn take_back<T: DeserializeOwned>(
        &self,
        purpose: Purpose,
        token: &str,
    ) -> Result<T, StoreError> {
        let txn = self.db.begin().await?;
        let payload = take_token(&txn, purpose, token).await?;
        txn.commit().await?;
        read_payload(purpose, &payload)
    }

    /// 預けたものを、預けたまま見る
    pub async fn look_at<T: DeserializeOwned>(
        &self,
        purpose: Purpose,
        token: &str,
    ) -> Result<T, StoreError> {
        let row = one_time_token::Entity::find_by_id(token_hash(token))
            .one(&self.db)
            .await?
            .filter(|row| row.purpose == purpose.as_str() && row.expires_at > now_ms())
            .ok_or(StoreError::BadCredentials)?;
        read_payload(purpose, &row.payload)
    }

    /// 預けたものがあれば捨てる
    pub async fn discard(&self, purpose: Purpose, token: &str) -> Result<(), StoreError> {
        one_time_token::Entity::delete_by_id(token_hash(token))
            .filter(one_time_token::Column::Purpose.eq(purpose.as_str()))
            .exec(&self.db)
            .await?;
        Ok(())
    }
}

fn read_payload<T: DeserializeOwned>(purpose: Purpose, payload: &str) -> Result<T, StoreError> {
    serde_json::from_str(payload)
        .map_err(|e| StoreError::Corrupt(format!("{}: {e}", purpose.as_str())))
}

/// 開いているアカウントのページを使えなくする
pub(super) async fn close_account_pages(
    txn: &impl ConnectionTrait,
    account: Uuid,
) -> Result<(), StoreError> {
    let payload = serde_json::to_string(&account).unwrap_or_default();
    one_time_token::Entity::delete_many()
        .filter(one_time_token::Column::Purpose.eq(Purpose::AccountPage.as_str()))
        .filter(one_time_token::Column::Payload.eq(payload))
        .exec(txn)
        .await?;
    Ok(())
}

fn delay_after(failures: i64) -> Duration {
    let Ok(over) = u32::try_from(failures - FREE_ATTEMPTS) else {
        return Duration::ZERO;
    };
    FIRST_DELAY
        .saturating_mul(2u32.saturating_pow(over))
        .min(LONGEST_DELAY)
}

pub(super) fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// 結び付いた②。まだ無ければ `None`
pub(super) fn linked_principal(
    row: &login_account::Model,
) -> Result<Option<Principal>, StoreError> {
    match (row.user_id, &row.root) {
        (Some(user), Some(root)) => Ok(Some(Principal {
            user: UserId(user),
            root: KeyId(fixed(root)?),
        })),
        _ => Ok(None),
    }
}

pub(super) async fn put_token(
    db: &impl ConnectionTrait,
    purpose: Purpose,
    payload: &str,
    lifetime: Duration,
) -> Result<String, StoreError> {
    let token = random_token();
    one_time_token::Entity::insert(one_time_token::ActiveModel {
        hash: Set(token_hash(&token)),
        purpose: Set(purpose.as_str().into()),
        payload: Set(payload.into()),
        expires_at: Set(now_ms() + millis(lifetime)),
    })
    .exec_without_returning(db)
    .await?;
    Ok(token)
}

/// 値を使い切って、付けておいた中身を返す
///
/// 消せた 1 つの要求だけが使える。同時に来たほかの要求は、消えた行を見つけられずに失敗する。
pub(super) async fn take_token(
    txn: &impl ConnectionTrait,
    purpose: Purpose,
    token: &str,
) -> Result<String, StoreError> {
    let hash = token_hash(token);
    // 読む前に、値を変えない更新で行をロックする（`lock_space` と同じやり方）
    one_time_token::Entity::update_many()
        .col_expr(
            one_time_token::Column::Purpose,
            Expr::col(one_time_token::Column::Purpose),
        )
        .filter(one_time_token::Column::Hash.eq(hash.clone()))
        .exec(txn)
        .await?;
    let row = one_time_token::Entity::find_by_id(hash.clone())
        .one(txn)
        .await?
        .filter(|row| row.purpose == purpose.as_str() && row.expires_at > now_ms())
        .ok_or(StoreError::BadCredentials)?;
    one_time_token::Entity::delete_by_id(hash).exec(txn).await?;
    Ok(row.payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_are_compared_without_case_and_spaces() {
        assert_eq!(
            normalize_email(" Ann@Example.COM ").as_deref(),
            Some("ann@example.com")
        );
        for wrong in ["", "ann", "@example.com", "ann@", "a nn@example.com"] {
            assert_eq!(normalize_email(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn waiting_grows_and_stops_growing() {
        assert_eq!(delay_after(4), Duration::ZERO);
        assert_eq!(delay_after(5), FIRST_DELAY);
        assert_eq!(delay_after(6), FIRST_DELAY * 2);
        assert_eq!(delay_after(1000), LONGEST_DELAY);
    }
}
