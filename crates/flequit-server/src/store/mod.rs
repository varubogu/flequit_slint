//! 預かったデータの保存と、読み書きの可否の判定
//!
//! SQLite と PostgreSQL で同じコードが動く。書き込みは置き場ごとに直列化する（[`lock_space`]）。
//! ログインしているか、端末が承認済みかは、呼び出す側が確かめてから [`Principal`] を渡す。

mod account_removal;
mod accounts;
mod browsers;
mod calendar_feeds;
mod cipher;
mod content;
mod conversion;
mod devices;
mod entities;
mod error;
mod items;
mod login_methods;
mod members;
mod migration;
mod notices;
mod principals;
mod readable;
mod sessions;
mod space_keys;
mod spaces;
mod usage;
mod web;
mod web_start;

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend,
    EntityTrait, QueryFilter, Set, TransactionTrait,
};
use sea_orm_migration::MigratorTrait;
use uuid::Uuid;

pub use accounts::{AuthorizationGrant, LoginAccount, Purpose, normalize_email};
pub use browsers::{RecoveryChallenge, WaitingBrowser, recovery_message};
pub use calendar_feeds::CalendarFeedRecord;
pub use cipher::StorageKey;
pub use content::{ContentState, ContentStatus, Finalized, Unfinished, WaitingReason};
pub use conversion::{ChangeInfo, ConversionLimits, Progress, SwitchReport};
pub use devices::PendingDevice;
pub use error::StoreError;
pub use items::{ItemPage, PageLimit, PushOutcome, RejectReason, StoredItem};
pub use login_methods::{
    AccountSummary, Identity, IdentityMethod, LoginMethods, Method, PasskeyMethod, StoredPasskey,
    UsableMethods,
};
pub use members::MemberRequest;
pub use notices::{Notice, Notices, Topic};
pub use readable::{AssembledCopy, SpaceVersion, VisibleSpace};
pub use sessions::{Client, IssuedTokens, REFRESH_TOKEN_LIFETIME, Session, SessionSummary};
pub use space_keys::{NewKeys, SpaceKeys};
pub use spaces::SpaceStatus;
pub use web::{Joining, Membership, WebBatch, WebChange, WebKey, WebPlace};
pub use web_start::{FirstDocument, StartChallenge, WebStart};

use flequit_infrastructure_automerge::signatures::SecretKey;
use flequit_sync::SpaceId;

/// SQLite で、別の書き込みが終わるのを待つ上限
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(10);

/// 預かったデータの保存
#[derive(Clone, Debug)]
pub struct Store {
    db: DatabaseConnection,
    key: StorageKey,
    id: Uuid,
    /// SQLite のファイル。PostgreSQL では無い
    file: Option<PathBuf>,
    board: notices::Board,
    /// 書いている端末のセッション（[`Store::acting_in`]）
    acting: Option<Uuid>,
    /// 1 人が預けられるバイト数。`None` なら限りが無い
    storage_limit: Option<u64>,
}

impl Store {
    /// `url`（`sqlite://…` か `postgres://…`）につなぎ、表を最新の形にする
    ///
    /// `key` は保存時の鍵。前に使ったものと違えば、読めないデータを混ぜる前に失敗する。
    pub async fn connect(url: &str, key: StorageKey) -> Result<Self, StoreError> {
        if url.starts_with("postgres") && !cfg!(feature = "postgres") {
            return Err(StoreError::Configuration(
                "this server was built without PostgreSQL support (feature `postgres`)".into(),
            ));
        }
        let mut options = ConnectOptions::new(url);
        options.sqlx_logging(false).map_sqlx_sqlite_opts(|options| {
            options
                .create_if_missing(true)
                .pragma("journal_mode", "WAL")
                .foreign_keys(true)
                .busy_timeout(SQLITE_BUSY_TIMEOUT)
        });
        let db = Database::connect(options).await?;
        migrate(&db).await?;
        let id = store_identity(&db, &key).await?;
        let file = url.strip_prefix("sqlite:").map(|rest| {
            let path = rest.strip_prefix("//").unwrap_or(rest);
            PathBuf::from(path.split('?').next().unwrap_or(path))
        });
        Ok(Self {
            db,
            key,
            id,
            file,
            board: notices::Board::new(),
            acting: None,
            storage_limit: None,
        })
    }

    /// 1 人が預けられる量を、`limit` バイトまでにする
    pub fn with_storage_limit(self, limit: Option<u64>) -> Self {
        Self {
            storage_limit: limit,
            ..self
        }
    }

    pub fn storage_limit(&self) -> Option<u64> {
        self.storage_limit
    }

    /// データベースの識別子。端末は受け取った位置をこれと組で覚え、違えば初めから受け取り直す
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// 識別子を新しくする。バックアップから戻した後に使い、端末に初めから受け取り直させる
    ///
    /// 委ねられた鍵も捨てる。使い続けると、端末がもう受け取った連番に、違う変更を署名してしまう。
    pub async fn renew_id(&mut self) -> Result<Uuid, StoreError> {
        use entities::meta;

        self.forget_web_keys().await?;
        let id = Uuid::new_v4();
        meta::Entity::update_many()
            .col_expr(meta::Column::StoreId, id.into())
            .col_expr(
                meta::Column::KeyCheck,
                self.key.encrypt(IDENTITY_CONTEXT, id.as_bytes())?.into(),
            )
            .exec(&self.db)
            .await?;
        self.id = id;
        Ok(id)
    }

    /// アクセストークンに署名する鍵。初めて呼ばれたときに作り、同じデータベースを使うサーバで共有する
    pub async fn token_key(&self) -> Result<SecretKey, StoreError> {
        use entities::server_secret;

        const NAME: &str = "access_token_key";
        const CONTEXT: &[u8] = b"flequit/access-token-key/v1";

        let made = SecretKey::generate();
        server_secret::Entity::insert(server_secret::ActiveModel {
            name: Set(NAME.into()),
            value: Set(self.key.encrypt(CONTEXT, &made.to_bytes())?),
        })
        .on_conflict_do_nothing_on([server_secret::Column::Name])
        .exec_without_returning(&self.db)
        .await?;
        let row = server_secret::Entity::find_by_id(NAME.to_string())
            .one(&self.db)
            .await?
            .ok_or_else(|| StoreError::Corrupt("the token key is missing".into()))?;
        Ok(SecretKey::from_bytes(&fixed(
            &self.key.decrypt(CONTEXT, &row.value)?,
        )?))
    }

    pub async fn close(self) -> Result<(), StoreError> {
        Ok(self.db.close().await?)
    }
}

/// 識別子の見本を暗号化するときの、置き場所の印
const IDENTITY_CONTEXT: &[u8] = b"flequit/store-id/v1";

/// 表を最新の形にする。PostgreSQL では、同時に起動したほかのサーバが作り終えるのを待つ
async fn migrate(db: &DatabaseConnection) -> Result<(), StoreError> {
    /// このアプリの移行であることを示す番号（値に意味は無い）
    const LOCK: i64 = 0x666c_6571_7569_7401;

    if db.get_database_backend() != DbBackend::Postgres {
        return Ok(migration::Migrator::up(db, None).await?);
    }
    let lock = db.begin().await?;
    lock.execute_unprepared(&format!("SELECT pg_advisory_xact_lock({LOCK})"))
        .await?;
    migration::Migrator::up(db, None).await?;
    lock.commit().await?;
    Ok(())
}

/// 識別子を読む。無ければ作り、保存時の鍵で暗号化した見本と一緒に書く
async fn store_identity(db: &DatabaseConnection, key: &StorageKey) -> Result<Uuid, StoreError> {
    use entities::meta;

    const ROW: i32 = 1;

    let id = Uuid::new_v4();
    // 複数台が同時に初めて起動しても、残るのは先に書いた 1 行だけ
    meta::Entity::insert(meta::ActiveModel {
        id: Set(ROW),
        store_id: Set(id),
        key_check: Set(key.encrypt(IDENTITY_CONTEXT, id.as_bytes())?),
    })
    .on_conflict_do_nothing_on([meta::Column::Id])
    .exec_without_returning(db)
    .await?;
    let row = meta::Entity::find_by_id(ROW)
        .one(db)
        .await?
        .ok_or_else(|| StoreError::Corrupt("the store has no identity".into()))?;
    match key.decrypt(IDENTITY_CONTEXT, &row.key_check) {
        Ok(check) if check == row.store_id.as_bytes() => Ok(row.store_id),
        _ => Err(StoreError::Configuration(
            "the storage key is not the one this database was created with".into(),
        )),
    }
}

/// 置き場への書き込みを、トランザクションが終わるまで独り占めする
///
/// 値を変えない更新を最初に行う。PostgreSQL では置き場の行がロックされ、SQLite では書き込みの
/// トランザクションになる。読んでから書くと、SQLite では途中で書き込みへ切り替えられずに失敗することがある。
async fn lock_space(
    txn: &impl ConnectionTrait,
    space: SpaceId,
) -> Result<entities::space::Model, StoreError> {
    use entities::space;

    space::Entity::update_many()
        .col_expr(space::Column::LastSeq, Expr::col(space::Column::LastSeq))
        .filter(space::Column::Id.eq(space.0))
        .exec(txn)
        .await?;
    space::Entity::find_by_id(space.0)
        .one(txn)
        .await?
        .ok_or(StoreError::NotFound)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

/// 連番をデータベースの整数へ
fn to_db(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::Invalid("a sequence number is too large".into()))
}

/// データベースの整数を連番へ
fn from_db(value: i64) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| StoreError::Corrupt("a sequence number is negative".into()))
}

fn fixed<const N: usize>(bytes: &[u8]) -> Result<[u8; N], StoreError> {
    bytes
        .try_into()
        .map_err(|_| StoreError::Corrupt(format!("expected {N} bytes")))
}
