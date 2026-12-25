//! 預かったデータの保存と、読み書きの可否の判定
//!
//! SQLite と PostgreSQL で同じコードが動く。書き込みは置き場ごとに直列化する（[`lock_space`]）。
//! ログインしているか、端末が承認済みかは、呼び出す側が確かめてから [`Principal`] を渡す。

mod cipher;
mod entities;
mod error;
mod items;
mod migration;
mod principals;
mod spaces;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection, EntityTrait,
    QueryFilter, Set,
};
use sea_orm_migration::MigratorTrait;
use uuid::Uuid;

pub use cipher::StorageKey;
pub use error::StoreError;
pub use items::{ItemPage, PageLimit, PushOutcome, RejectReason, StoredItem};
pub use spaces::SpaceStatus;

use flequit_sync::SpaceId;

/// SQLite で、別の書き込みが終わるのを待つ上限
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(10);

/// 預かったデータの保存
#[derive(Clone, Debug)]
pub struct Store {
    db: DatabaseConnection,
    key: StorageKey,
    id: Uuid,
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
        migration::Migrator::up(&db, None).await?;
        let id = store_identity(&db, &key).await?;
        Ok(Self { db, key, id })
    }

    /// データベースの識別子。端末は受け取った位置をこれと組で覚え、違えば初めから受け取り直す
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub async fn close(self) -> Result<(), StoreError> {
        Ok(self.db.close().await?)
    }
}

/// 識別子を読む。無ければ作り、保存時の鍵で暗号化した見本と一緒に書く
async fn store_identity(db: &DatabaseConnection, key: &StorageKey) -> Result<Uuid, StoreError> {
    use entities::meta;

    const ROW: i32 = 1;
    const AAD: &[u8] = b"flequit/store-id/v1";

    let id = Uuid::new_v4();
    // 複数台が同時に初めて起動しても、残るのは先に書いた 1 行だけ
    meta::Entity::insert(meta::ActiveModel {
        id: Set(ROW),
        store_id: Set(id),
        key_check: Set(key.encrypt(AAD, id.as_bytes())?),
    })
    .on_conflict_do_nothing_on([meta::Column::Id])
    .exec_without_returning(db)
    .await?;
    let row = meta::Entity::find_by_id(ROW)
        .one(db)
        .await?
        .ok_or_else(|| StoreError::Corrupt("the store has no identity".into()))?;
    match key.decrypt(AAD, &row.key_check) {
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
