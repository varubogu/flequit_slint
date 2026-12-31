//! アカウントに付けたログイン方法（パスワード、外部の ID プロバイダ、パスキー）

use std::collections::{HashMap, HashSet};

use sea_orm::{
    ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QueryOrder, Set, SqlErr,
    TransactionTrait,
};
use uuid::Uuid;

use super::accounts::{Purpose, close_account_pages, take_token};
use super::devices::lock_account;
use super::entities::{login_account, login_identity, passkey, session};
use super::notices::Topic;
use super::{Store, StoreError, now_ms};

/// 1 つのアカウントに付けられるパスキーの数
const MAX_PASSKEYS: usize = 20;

/// 外部の ID プロバイダが確かめた人
#[derive(Clone, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    pub issuer: String,
    /// 発行者の中で変わらない ID。見分けるのに使うのは `issuer` とこの組だけ
    pub subject: String,
    /// 画面に出す名前（メールアドレスかユーザー名）
    pub label: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IdentityMethod {
    pub id: Uuid,
    pub issuer: String,
    pub label: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PasskeyMethod {
    pub id: Uuid,
    pub credential_id: Vec<u8>,
    pub name: String,
}

/// アカウントのログイン方法
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct LoginMethods {
    /// パスワードでログインするときのメールアドレス
    pub email: Option<String>,
    pub identities: Vec<IdentityMethod>,
    pub passkeys: Vec<PasskeyMethod>,
}

/// 外すログイン方法
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Password,
    Identity(Uuid),
    Passkey(Uuid),
}

/// 今の設定で実際に使える方法
#[derive(Clone, Debug)]
pub struct UsableMethods {
    pub has_passwords: bool,
    pub issuers: Vec<String>,
    pub has_passkeys: bool,
}

impl UsableMethods {
    /// `without` を外した後も入れるか
    fn allow(&self, methods: &LoginMethods, without: Option<Method>) -> bool {
        let is_kept = |method| without != Some(method);
        (self.has_passwords && methods.email.is_some() && is_kept(Method::Password))
            || methods.identities.iter().any(|identity| {
                self.issuers.contains(&identity.issuer) && is_kept(Method::Identity(identity.id))
            })
            || (self.has_passkeys
                && methods
                    .passkeys
                    .iter()
                    .any(|passkey| is_kept(Method::Passkey(passkey.id))))
    }
}

/// ログインに使われたパスキー
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StoredPasskey {
    pub id: Uuid,
    pub account: Uuid,
    /// SubjectPublicKeyInfo（DER）
    pub public_key: Vec<u8>,
    pub counter: u32,
}

/// 運営者に見せるアカウント
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AccountSummary {
    pub id: Uuid,
    pub methods: LoginMethods,
    /// 預けている量
    pub stored_bytes: u64,
}

impl Store {
    /// 画面に出すアカウントの名前。メールアドレス、外部のアカウント、パスキーの順に、あるものを使う
    pub async fn name_of(&self, account: Uuid) -> Result<String, StoreError> {
        let methods = self.login_methods(account).await?;
        let identity = methods.identities.into_iter().next();
        let passkey = methods.passkeys.into_iter().next();
        Ok(methods
            .email
            .or(identity.map(|identity| identity.label))
            .or(passkey.map(|passkey| passkey.name))
            .unwrap_or_default())
    }

    pub async fn login_methods(&self, account: Uuid) -> Result<LoginMethods, StoreError> {
        methods_of(&self.db, account).await
    }

    /// 外部の ID プロバイダで確かめた人のアカウント。まだ無ければ `None`
    pub async fn account_of(&self, identity: &Identity) -> Result<Option<Uuid>, StoreError> {
        let row = login_identity::Entity::find()
            .filter(login_identity::Column::Issuer.eq(&identity.issuer))
            .filter(login_identity::Column::Subject.eq(&identity.subject))
            .one(&self.db)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        login_identity::Entity::update_many()
            .col_expr(login_identity::Column::LastUsedAt, now_ms().into())
            .col_expr(
                login_identity::Column::Label,
                identity.label.as_str().into(),
            )
            .filter(login_identity::Column::Id.eq(row.id))
            .exec(&self.db)
            .await?;
        Ok(Some(row.account_id))
    }

    /// パスワードの無いアカウントを作る。`invite` を渡すと、同じトランザクションでその招待を使う
    pub async fn register_identity(
        &self,
        identity: &Identity,
        invite: Option<&str>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::new_v4();
        let txn = self.db.begin().await?;
        if let Some(invite) = invite {
            take_token(&txn, Purpose::Invite, invite).await?;
        }
        login_account::Entity::insert(login_account::ActiveModel {
            id: Set(id),
            email: Set(None),
            password_hash: Set(None),
            user_id: Set(None),
            root: Set(None),
            created_at: Set(now_ms()),
        })
        .exec_without_returning(&txn)
        .await?;
        put_identity(&txn, id, identity).await?;
        txn.commit().await?;
        Ok(id)
    }

    /// 外部のアカウントを足す。ほかのアカウントのものなら断る
    pub async fn add_identity(&self, account: Uuid, identity: &Identity) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        lock_account(&txn, account).await?;
        put_identity(&txn, account, identity).await?;
        txn.commit().await?;
        Ok(())
    }

    /// パスワードを付けるか、変える
    pub async fn set_password(
        &self,
        account: Uuid,
        email: &str,
        password_hash: &str,
    ) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        lock_account(&txn, account).await?;
        login_account::Entity::update_many()
            .col_expr(login_account::Column::Email, email.into())
            .col_expr(login_account::Column::PasswordHash, password_hash.into())
            .filter(login_account::Column::Id.eq(account))
            .exec(&txn)
            .await
            .map_err(|error| taken(error, "email"))?;
        txn.commit().await?;
        Ok(())
    }

    /// パスワードでログインするときのメールアドレスを変える。パスワードの無いアカウントなら `NotAllowed`
    pub async fn change_email(&self, account: Uuid, email: &str) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        if lock_account(&txn, account).await?.password_hash.is_none() {
            return Err(StoreError::NotAllowed("the account has no password"));
        }
        login_account::Entity::update_many()
            .col_expr(login_account::Column::Email, email.into())
            .filter(login_account::Column::Id.eq(account))
            .exec(&txn)
            .await
            .map_err(|error| taken(error, "email"))?;
        txn.commit().await?;
        Ok(())
    }

    pub async fn add_passkey(
        &self,
        account: Uuid,
        credential_id: &[u8],
        public_key: &[u8],
        counter: u32,
        name: &str,
    ) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        lock_account(&txn, account).await?;
        if methods_of(&txn, account).await?.passkeys.len() >= MAX_PASSKEYS {
            return Err(StoreError::Invalid(format!(
                "an account has up to {MAX_PASSKEYS} passkeys"
            )));
        }
        passkey::Entity::insert(passkey::ActiveModel {
            id: Set(Uuid::new_v4()),
            account_id: Set(account),
            credential_id: Set(credential_id.into()),
            public_key: Set(public_key.into()),
            counter: Set(counter.into()),
            name: Set(name.into()),
            created_at: Set(now_ms()),
            last_used_at: Set(None),
            approves_browsers: Set(false),
        })
        .exec_without_returning(&txn)
        .await
        .map_err(|error| taken(error, "login"))?;
        txn.commit().await?;
        Ok(())
    }

    pub async fn passkey(&self, credential_id: &[u8]) -> Result<Option<StoredPasskey>, StoreError> {
        passkey::Entity::find()
            .filter(passkey::Column::CredentialId.eq(credential_id))
            .one(&self.db)
            .await?
            .map(|row| {
                Ok(StoredPasskey {
                    id: row.id,
                    account: row.account_id,
                    public_key: row.public_key,
                    counter: u32::try_from(row.counter)
                        .map_err(|_| StoreError::Corrupt("the counter of a passkey".into()))?,
                })
            })
            .transpose()
    }

    pub async fn note_passkey_use(&self, id: Uuid, counter: u32) -> Result<(), StoreError> {
        passkey::Entity::update_many()
            .col_expr(passkey::Column::Counter, i64::from(counter).into())
            .col_expr(passkey::Column::LastUsedAt, now_ms().into())
            .filter(passkey::Column::Id.eq(id))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    /// ログイン方法を外す。`usable` で入れる方法が残らないなら `NotAllowed`
    pub async fn remove_login_method(
        &self,
        account: Uuid,
        method: Method,
        usable: &UsableMethods,
    ) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        lock_account(&txn, account).await?;
        if !usable.allow(&methods_of(&txn, account).await?, Some(method)) {
            return Err(StoreError::NotAllowed("this is the last way to log in"));
        }
        match method {
            Method::Password => {
                login_account::Entity::update_many()
                    .col_expr(login_account::Column::Email, None::<String>.into())
                    .col_expr(login_account::Column::PasswordHash, None::<String>.into())
                    .filter(login_account::Column::Id.eq(account))
                    .exec(&txn)
                    .await?;
            }
            Method::Identity(id) => {
                login_identity::Entity::delete_by_id(id)
                    .filter(login_identity::Column::AccountId.eq(account))
                    .exec(&txn)
                    .await?;
            }
            Method::Passkey(id) => {
                passkey::Entity::delete_by_id(id)
                    .filter(passkey::Column::AccountId.eq(account))
                    .exec(&txn)
                    .await?;
            }
        }
        txn.commit().await?;
        Ok(())
    }

    /// すべてのアカウント。作った順
    pub async fn accounts(&self) -> Result<Vec<AccountSummary>, StoreError> {
        let mut identities: HashMap<Uuid, Vec<IdentityMethod>> = HashMap::new();
        for row in login_identity::Entity::find()
            .order_by_asc(login_identity::Column::CreatedAt)
            .all(&self.db)
            .await?
        {
            let methods = identities.entry(row.account_id).or_default();
            methods.push(identity_method(row));
        }
        let mut passkeys: HashMap<Uuid, Vec<PasskeyMethod>> = HashMap::new();
        for row in passkey::Entity::find()
            .order_by_asc(passkey::Column::CreatedAt)
            .all(&self.db)
            .await?
        {
            let methods = passkeys.entry(row.account_id).or_default();
            methods.push(passkey_method(row));
        }
        let mut stored = self.stored_bytes_of_all().await?;
        Ok(login_account::Entity::find()
            .order_by_asc(login_account::Column::CreatedAt)
            .order_by_asc(login_account::Column::Id)
            .all(&self.db)
            .await?
            .into_iter()
            .map(|row| AccountSummary {
                id: row.id,
                stored_bytes: row
                    .user_id
                    .zip(row.root)
                    .and_then(|person| stored.remove(&person))
                    .unwrap_or(0),
                methods: LoginMethods {
                    email: row.email,
                    identities: identities.remove(&row.id).unwrap_or_default(),
                    passkeys: passkeys.remove(&row.id).unwrap_or_default(),
                },
            })
            .collect())
    }

    /// `usable` ではログインできないアカウントの数
    pub async fn locked_out(&self, usable: &UsableMethods) -> Result<usize, StoreError> {
        let accounts = self.accounts().await?;
        Ok(accounts
            .iter()
            .filter(|account| !usable.allow(&account.methods, None))
            .count())
    }

    /// `name`（アカウントの ID、メールアドレス、外部のアカウントの名前）に当たるアカウント
    pub async fn accounts_named(&self, name: &str) -> Result<Vec<Uuid>, StoreError> {
        let id = Uuid::parse_str(name).ok();
        let email = super::normalize_email(name);
        let found: HashSet<Uuid> = self
            .accounts()
            .await?
            .into_iter()
            .filter(|account| {
                Some(account.id) == id
                    || (email.is_some() && account.methods.email == email)
                    || account
                        .methods
                        .identities
                        .iter()
                        .any(|identity| identity.label == name)
            })
            .map(|account| account.id)
            .collect();
        Ok(found.into_iter().collect())
    }

    /// すべての端末をサインアウトさせる。終わったセッションの数を返す
    pub async fn sign_out(&self, account: Uuid) -> Result<u64, StoreError> {
        let txn = self.db.begin().await?;
        let ended = session::Entity::delete_many()
            .filter(session::Column::AccountId.eq(account))
            .exec(&txn)
            .await?;
        close_account_pages(&txn, account).await?;
        self.commit(txn, [Topic::Account(account)]).await?;
        Ok(ended.rows_affected)
    }
}

async fn methods_of(db: &impl ConnectionTrait, account: Uuid) -> Result<LoginMethods, StoreError> {
    let row = login_account::Entity::find_by_id(account)
        .one(db)
        .await?
        .ok_or(StoreError::BadCredentials)?;
    Ok(LoginMethods {
        email: row.email,
        identities: login_identity::Entity::find()
            .filter(login_identity::Column::AccountId.eq(account))
            .order_by_asc(login_identity::Column::CreatedAt)
            .all(db)
            .await?
            .into_iter()
            .map(identity_method)
            .collect(),
        passkeys: passkey::Entity::find()
            .filter(passkey::Column::AccountId.eq(account))
            .order_by_asc(passkey::Column::CreatedAt)
            .all(db)
            .await?
            .into_iter()
            .map(passkey_method)
            .collect(),
    })
}

fn identity_method(row: login_identity::Model) -> IdentityMethod {
    IdentityMethod {
        id: row.id,
        issuer: row.issuer,
        label: row.label,
    }
}

fn passkey_method(row: passkey::Model) -> PasskeyMethod {
    PasskeyMethod {
        id: row.id,
        credential_id: row.credential_id,
        name: row.name,
    }
}

async fn put_identity(
    txn: &impl ConnectionTrait,
    account: Uuid,
    identity: &Identity,
) -> Result<(), StoreError> {
    login_identity::Entity::insert(login_identity::ActiveModel {
        id: Set(Uuid::new_v4()),
        account_id: Set(account),
        issuer: Set(identity.issuer.clone()),
        subject: Set(identity.subject.clone()),
        label: Set(identity.label.clone()),
        created_at: Set(now_ms()),
        last_used_at: Set(None),
    })
    .exec_without_returning(txn)
    .await
    .map_err(|error| taken(error, "login"))?;
    Ok(())
}

fn taken(error: DbErr, what: &'static str) -> StoreError {
    match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => StoreError::AlreadyInUse(what),
        _ => error.into(),
    }
}
