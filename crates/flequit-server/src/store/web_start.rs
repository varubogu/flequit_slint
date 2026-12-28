//! アプリを使わずに、ブラウザだけで始める
//!
//! ②と復旧鍵はブラウザが作る。サーバが受け取るのは公開鍵と署名だけで、復旧鍵は知らない。端末鍵はまだ無く、変更に
//! 署名するのは委ねられた鍵だけになる。
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「Web だけで始める」

use std::time::Duration;

use automerge::Change;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::{
    KeyEntry, KeyEntryOp, KeyRole, PublicKey, SecretKey, SignedDocumentId,
};
use flequit_sync::{DocumentKind, Principal};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, TransactionTrait};
use uuid::Uuid;

use super::accounts::{Purpose, linked_principal, put_token, take_token};
use super::browsers::{approve, recovery_message};
use super::devices::{link_account, lock_account};
use super::entities::{login_identity, principal, session};
use super::items::{Intake, Signed};
use super::notices::Topic;
use super::principals::insert_key_entries;
use super::web::{insert_web_key, open_space};
use super::{Session, Store, StoreError, fixed};

const NONCE_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// 始めるときに署名してもらうもの
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StartChallenge {
    pub nonce: [u8; 32],
    /// 代わりに署名するために、認めてもらう鍵
    pub key: PublicKey,
}

/// ブラウザが作った②と、その復旧鍵を持っている証拠
#[derive(Clone, Debug)]
pub struct WebStart {
    pub nonce: [u8; 32],
    /// 復旧鍵が自分自身を追加する、鍵の一覧の起点
    pub root: KeyEntry,
    /// サーバの鍵を認める項目
    pub delegation: KeyEntry,
    /// [`recovery_message`] への、復旧鍵の署名
    pub signature: [u8; 64],
}

impl WebStart {
    /// 項目の名乗る②。署名はまだ確かめていない
    pub fn principal(&self) -> Principal {
        Principal {
            user: self.root.user,
            root: self.root.by,
        }
    }
}

/// 始めるときに作る文書と、その最初の変更
pub struct FirstDocument {
    pub kind: DocumentKind,
    pub doc: SignedDocumentId,
    pub change: Change,
}

impl Store {
    /// アカウントとログインが、ブラウザだけで始めてよいものか
    ///
    /// パスワードだけでは始めさせない。パスキーは足してあるだけでなく、それで入ったことを求める。使えることが
    /// 確かで、次のブラウザの承認にもなる。
    pub async fn may_start_on_web(&self, session: &Session) -> Result<bool, StoreError> {
        if !session.is_browser || session.principal.is_some() {
            return Ok(false);
        }
        let with_passkey = session::Entity::find_by_id(session.id)
            .one(&self.db)
            .await?
            .is_some_and(|row| row.passkey_id.is_some());
        let identities = login_identity::Entity::find()
            .filter(login_identity::Column::AccountId.eq(session.account))
            .count(&self.db)
            .await?;
        Ok(with_passkey || identities > 0)
    }

    async fn require_starter(&self, session: &Session) -> Result<(), StoreError> {
        self.readable_only().await?;
        match self.may_start_on_web(session).await? {
            true => Ok(()),
            false => Err(StoreError::NotAllowed("this login cannot start on the web")),
        }
    }

    /// 始めるための 1 度きりの値と、認めてもらう鍵。②はまだ無いので、鍵は値と一緒に覚えておく
    pub async fn start_challenge(&self, session: &Session) -> Result<StartChallenge, StoreError> {
        self.require_starter(session).await?;
        let secret = SecretKey::generate();
        let sealed = self
            .key
            .encrypt(&start_context(session.id), &secret.to_bytes())?;
        let token = put_token(
            &self.db,
            Purpose::WebStart,
            &URL_SAFE_NO_PAD.encode(sealed),
            NONCE_LIFETIME,
        )
        .await?;
        let bytes = URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|e| StoreError::Corrupt(e.to_string()))?;
        Ok(StartChallenge {
            nonce: fixed(&bytes)?,
            key: secret.public_key(),
        })
    }

    /// アカウントに②を結び付け、`documents` を書き、このブラウザを承認する。どれかができなければ、何もしない
    ///
    /// `server` は公開 URL。
    pub async fn start_on_web(
        &self,
        session: &Session,
        server: &str,
        start: &WebStart,
        documents: &[FirstDocument],
    ) -> Result<(), StoreError> {
        self.require_starter(session).await?;
        let refused = || StoreError::Invalid("the proof of the recovery key does not hold".into());
        let txn = self.db.begin().await?;
        let sealed = take_token(
            &txn,
            Purpose::WebStart,
            &URL_SAFE_NO_PAD.encode(start.nonce),
        )
        .await
        .map_err(|error| match error {
            StoreError::BadCredentials => refused(),
            other => other,
        })?;
        let sealed = URL_SAFE_NO_PAD
            .decode(sealed)
            .map_err(|e| StoreError::Corrupt(e.to_string()))?;
        // 別のブラウザに渡した値は、ここで復号できない
        let secret = self
            .key
            .decrypt(&start_context(session.id), &sealed)
            .map_err(|_| refused())?;
        let secret = SecretKey::from_bytes(&fixed(&secret)?);

        let person = start.principal();
        let message = recovery_message(server, session.id, &start.nonce);
        let is_root = matches!(
            &start.root.op,
            KeyEntryOp::Add { role: KeyRole::Recovery, public_key }
                if public_key.key_id() == person.root
                    && public_key.verify(&message, &start.signature)
        );
        let is_delegation = matches!(
            &start.delegation.op,
            KeyEntryOp::Add { role: KeyRole::Server, public_key }
                if *public_key == secret.public_key()
        );
        if !is_root || !is_delegation || start.delegation.user != person.user {
            return Err(refused());
        }

        let account = lock_account(&txn, session.account).await?;
        if linked_principal(&account)?.is_some() {
            return Err(StoreError::AlreadyInUse("account"));
        }
        // ここで始めるのは、だれも知らない人だけ。ほかで使っている②は、アプリが鍵の一覧ごと結び付ける
        let known = principal::Entity::find()
            .filter(principal::Column::UserId.eq(person.user.0))
            .count(&txn)
            .await?;
        if known > 0 {
            return Err(StoreError::AlreadyInUse("user"));
        }
        let entries = [start.root.clone(), start.delegation.clone()];
        insert_key_entries(&txn, &person, &entries).await?;
        link_account(&txn, account.id, &person).await?;
        insert_web_key(&txn, &self.key, &person, &secret).await?;

        let mut topics = vec![Topic::Person(person), Topic::Account(session.account)];
        for document in documents {
            let space = open_space(&txn, &secret, &person, document.doc, document.kind).await?;
            let mut intake = Intake::open(&txn, &self.key, space, &person).await?;
            if let Some(reason) = intake
                .sign_and_store(&secret, Signed::Change(&document.change))
                .await?
            {
                return Err(StoreError::Invalid(format!("change: {reason:?}")));
            }
            intake.finish().await?;
            topics.push(Topic::Space(space));
        }
        approve(&txn, session.id).await?;
        self.acting_in(session.id).commit(txn, topics).await
    }
}

/// 鍵を結び付ける相手。ほかのブラウザに渡した値では復号できない
fn start_context(session: Uuid) -> Vec<u8> {
    let mut context = b"flequit/web-start/v1\0".to_vec();
    context.extend_from_slice(session.as_bytes());
    context
}
