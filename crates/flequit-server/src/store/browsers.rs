//! ログイン中のブラウザと、その承認
//!
//! ブラウザは鍵を持たないので、端末のように鍵の一覧では決められない。承認はセッションに付け、このサーバが守る。
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「ログインと承認」

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::{
    KeyEntry, KeyEntryOp, KeyList, KeyRole, PublicKey,
};
use flequit_sync::Principal;
use sea_orm::sea_query::Query;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, TransactionTrait,
};
use uuid::Uuid;

use super::accounts::{Purpose, millis, put_token, take_token};
use super::entities::{login_account, passkey, refresh_token, session};
use super::notices::Topic;
use super::principals::{insert_key_entries, key_list};
use super::{REFRESH_TOKEN_LIFETIME, Session, Store, StoreError, fixed, now_ms};
use crate::secret::{random_bytes, token_hash};

/// 承認を待てる時間。待っているページが開いていれば延びる
pub(super) const WAITING_LIFETIME: Duration = Duration::from_secs(60 * 60);

const NONCE_LIFETIME: Duration = Duration::from_secs(5 * 60);

const RECOVERY_DOMAIN: &[u8] = b"flequit/browser-approval/v1\0";

/// 承認を待っているブラウザ
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WaitingBrowser {
    /// そのブラウザのセッションの ID
    pub id: Uuid,
    pub name: String,
    /// ブラウザの画面にも出ている、見比べる値
    pub confirmation_code: String,
    /// UNIX 時刻（ミリ秒）
    pub created_at: i64,
}

/// 復旧鍵で承認するときに署名するもの
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RecoveryChallenge {
    pub nonce: [u8; 32],
    /// まだ委ねられていない鍵。復旧鍵で一緒に認めてもらう
    pub key: Option<PublicKey>,
}

/// 復旧鍵で署名するバイト列。`server` は公開 URL
pub fn recovery_message(server: &str, session: Uuid, nonce: &[u8; 32]) -> Vec<u8> {
    let mut bytes = RECOVERY_DOMAIN.to_vec();
    bytes.extend_from_slice(&(server.len() as u32).to_be_bytes());
    bytes.extend_from_slice(server.as_bytes());
    bytes.extend_from_slice(session.as_bytes());
    bytes.extend_from_slice(nonce);
    bytes
}

/// 見比べる値（6 桁 × 2 組）。端末の確認コードと同じ形
pub(super) fn new_confirmation_code() -> String {
    let number = u64::from_be_bytes(random_bytes()) % 1_000_000_000_000;
    format!("{:06} {:06}", number / 1_000_000, number % 1_000_000)
}

impl Store {
    /// ブラウザのログインを続ける。`token` は同じものを使い続ける
    ///
    /// 端末のように使うたびに取り替えると、応答が届く前にページを閉じただけで、承認からやり直しになる。値はスクリプトから
    /// 読めないクッキーにだけ置く。
    pub async fn renew_browser(&self, token: &str) -> Result<Session, StoreError> {
        let row = refresh_token::Entity::find_by_id(token_hash(token))
            .one(&self.db)
            .await?
            .ok_or(StoreError::BadCredentials)?;
        let session = self
            .session(row.session_id)
            .await?
            .filter(|session| session.is_browser)
            .ok_or(StoreError::BadCredentials)?;
        let lifetime = match session.is_approved {
            true => REFRESH_TOKEN_LIFETIME,
            false => WAITING_LIFETIME,
        };
        let now = now_ms();
        session::Entity::update_many()
            .col_expr(session::Column::LastUsedAt, now.into())
            .col_expr(session::Column::ExpiresAt, (now + millis(lifetime)).into())
            .filter(session::Column::Id.eq(session.id))
            .exec(&self.db)
            .await?;
        Ok(session)
    }

    /// 承認を待っているブラウザの画面に出す値。ブラウザでなければ `None`
    pub async fn confirmation_code(&self, session: Uuid) -> Result<Option<String>, StoreError> {
        Ok(session::Entity::find_by_id(session)
            .one(&self.db)
            .await?
            .and_then(|row| row.browser_code))
    }

    /// アカウントの、承認を待っているブラウザ。古い順
    pub async fn waiting_browsers(
        &self,
        session: &Session,
    ) -> Result<Vec<WaitingBrowser>, StoreError> {
        require_approved(session)?;
        let mut waiting = Vec::new();
        for row in session::Entity::find()
            .filter(session::Column::AccountId.eq(session.account))
            .filter(session::Column::IsBrowser.eq(true))
            .filter(session::Column::ExpiresAt.gt(now_ms()))
            .order_by_asc(session::Column::CreatedAt)
            .order_by_asc(session::Column::Id)
            .all(&self.db)
            .await?
        {
            let is_waiting = self
                .load(&self.db, row.id)
                .await?
                .is_some_and(|session| !session.is_approved);
            if let (true, Some(confirmation_code)) = (is_waiting, row.browser_code) {
                waiting.push(WaitingBrowser {
                    id: row.id,
                    name: row.device_name,
                    confirmation_code,
                    created_at: row.created_at,
                });
            }
        }
        Ok(waiting)
    }

    /// 承認された端末かブラウザ `session` が、ブラウザ `id` を承認する。`code` は利用者が見比べたもの
    pub async fn approve_browser(
        &self,
        session: &Session,
        id: Uuid,
        code: &str,
    ) -> Result<(), StoreError> {
        let waiting = self.waiting_browsers(session).await?;
        let browser = waiting
            .iter()
            .find(|browser| browser.id == id)
            .ok_or(StoreError::NotFound)?;
        if browser.confirmation_code != code {
            return Err(StoreError::Invalid(
                "the confirmation code is another one".into(),
            ));
        }
        let txn = self.db.begin().await?;
        approve(&txn, id).await?;
        // 鍵を先に認めてもらう。無いまま承認すると、書けないブラウザができる
        if !self
            .load(&txn, id)
            .await?
            .is_some_and(|browser| browser.is_approved)
        {
            return Err(StoreError::NotDelegated);
        }
        self.acting_in(session.id)
            .commit(txn, [Topic::Account(session.account)])
            .await
    }

    /// 復旧鍵で承認してもらうための、1 度きりの値
    pub async fn recovery_challenge(
        &self,
        session: &Session,
    ) -> Result<RecoveryChallenge, StoreError> {
        let principal = waiting_principal(session)?;
        let key = self.web_key(&principal).await?;
        let token = put_token(
            &self.db,
            Purpose::BrowserRecovery,
            &session.id.to_string(),
            NONCE_LIFETIME,
        )
        .await?;
        let bytes = URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|e| StoreError::Corrupt(e.to_string()))?;
        Ok(RecoveryChallenge {
            nonce: fixed(&bytes)?,
            key: (!key.is_approved).then_some(key.public_key),
        })
    }

    /// 復旧鍵を持つ人のブラウザとして承認する。`server` は公開 URL、`entry` はサーバの鍵を認める項目
    pub async fn approve_with_recovery(
        &self,
        session: &Session,
        server: &str,
        nonce: &[u8; 32],
        signature: &[u8; 64],
        entry: Option<&KeyEntry>,
    ) -> Result<(), StoreError> {
        let principal = waiting_principal(session)?;
        let refused = || StoreError::Invalid("the proof of the recovery key does not hold".into());
        let txn = self.db.begin().await?;
        let issued_to = take_token(
            &txn,
            Purpose::BrowserRecovery,
            &URL_SAFE_NO_PAD.encode(nonce),
        )
        .await
        .map_err(|error| match error {
            StoreError::BadCredentials => refused(),
            other => other,
        })?;
        let list = key_list(&txn, &principal).await?;
        let recovery = list.key(&principal.root).ok_or_else(refused)?.public_key;
        let message = recovery_message(server, session.id, nonce);
        if issued_to != session.id.to_string() || !recovery.verify(&message, signature) {
            return Err(refused());
        }
        if let Some(entry) = entry {
            // ここから入れられるのは、サーバの鍵を認めることだけ
            let key = self.web_public_key(&txn, &principal).await?;
            let is_ours = matches!(
                &entry.op,
                KeyEntryOp::Add { role: KeyRole::Server, public_key } if Some(*public_key) == key
            );
            if !is_ours {
                return Err(StoreError::Invalid(
                    "the key entry is not for this server".into(),
                ));
            }
            insert_key_entries(&txn, &principal, std::slice::from_ref(entry)).await?;
        }
        approve(&txn, session.id).await?;
        if !self
            .load(&txn, session.id)
            .await?
            .is_some_and(|browser| browser.is_approved)
        {
            return Err(StoreError::NotDelegated);
        }
        let topics = [Topic::Person(principal), Topic::Account(session.account)];
        self.acting_in(session.id).commit(txn, topics).await
    }
}

fn require_approved(session: &Session) -> Result<(), StoreError> {
    match session.is_approved {
        true => Ok(()),
        false => Err(StoreError::DeviceNotApproved),
    }
}

fn waiting_principal(session: &Session) -> Result<Principal, StoreError> {
    session
        .principal
        .filter(|_| session.is_browser)
        .ok_or(StoreError::NotAllowed("no user is linked to the browser"))
}

/// ブラウザを承認する。パスキーで入っていれば、そのパスキーは次から承認になる
///
/// パスキーを足すのに要るのはログインだけなので、足しただけのものは信じない。信じると、パスワードを盗んだ人が、
/// 自分のパスキーを足して承認を避けられる。
pub(super) async fn approve(txn: &impl ConnectionTrait, id: Uuid) -> Result<(), StoreError> {
    let now = now_ms();
    session::Entity::update_many()
        .col_expr(session::Column::ApprovedAt, now.into())
        .col_expr(
            session::Column::ExpiresAt,
            (now + millis(REFRESH_TOKEN_LIFETIME)).into(),
        )
        .filter(session::Column::Id.eq(id))
        .filter(session::Column::IsBrowser.eq(true))
        .exec(txn)
        .await?;
    let row = session::Entity::find_by_id(id).one(txn).await?;
    if let Some(passkey) = row.and_then(|row| row.passkey_id) {
        passkey::Entity::update_many()
            .col_expr(passkey::Column::ApprovesBrowsers, true.into())
            .filter(passkey::Column::Id.eq(passkey))
            .exec(txn)
            .await?;
    }
    Ok(())
}

/// サーバの鍵を 1 つも認めていないなら、`principal` のブラウザをすべてサインアウトさせる
pub(super) async fn end_browsers_unless_delegated(
    txn: &impl ConnectionTrait,
    principal: &Principal,
    list: &KeyList,
) -> Result<(), StoreError> {
    let is_delegated = list
        .keys()
        .any(|(_, key)| key.role == KeyRole::Server && key.cutoff.is_none());
    if is_delegated {
        return Ok(());
    }
    let accounts = Query::select()
        .column(login_account::Column::Id)
        .from(login_account::Entity)
        .and_where(login_account::Column::UserId.eq(principal.user.0))
        .and_where(login_account::Column::Root.eq(principal.root.0.to_vec()))
        .take();
    session::Entity::delete_many()
        .filter(session::Column::IsBrowser.eq(true))
        .filter(session::Column::AccountId.in_subquery(accounts))
        .exec(txn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_two_groups_of_six_digits() {
        let code = new_confirmation_code();
        let groups: Vec<_> = code.split(' ').collect();
        assert_eq!(groups.len(), 2, "{code}");
        for group in groups {
            assert!(group.len() == 6 && group.bytes().all(|c| c.is_ascii_digit()));
        }
    }
}
