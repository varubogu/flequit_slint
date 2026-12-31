//! SQLiteデータベース接続の管理
//!
//! シングルトンパターンでデータベース接続を管理し、
//! アプリケーション全体で単一の接続を共有する。

use crate::errors::sqlite_error::SQLiteError;
use async_trait::async_trait;
use flequit_model::traits::TransactionManager;
use flequit_types::errors::repository_error::RepositoryError;
use sea_orm::{
    ConnectOptions, Database, DatabaseConnection, DatabaseTransaction, TransactionTrait,
};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::{OnceCell, RwLock};

/// SQLiteデータベース接続のシングルトン管理
#[derive(Debug)]
pub struct DatabaseManager {
    connection: OnceCell<DatabaseConnection>,
    database_path: String,
}

/// グローバルなDatabaseManagerのシングルトンインスタンス
static DATABASE_MANAGER: OnceCell<Arc<RwLock<DatabaseManager>>> = OnceCell::const_new();

impl DatabaseManager {
    /// 新しいデータベースマネージャーを作成（プライベート）
    fn new(database_path: impl Into<String>) -> Self {
        Self {
            connection: OnceCell::new(),
            database_path: database_path.into(),
        }
    }

    /// テスト用: 指定パスで新しいDatabaseManagerを作成
    pub fn new_for_test(database_path: impl Into<String>) -> Self {
        Self::new(database_path)
    }

    /// 指定パスで新しいDatabaseManagerを作成する。
    ///
    /// アプリケーションがプラットフォーム層で解決したパスを明示的に渡す場合に使用する。
    pub fn new_with_path(database_path: impl Into<String>) -> Self {
        Self::new(database_path)
    }

    /// シングルトンインスタンスを取得
    pub async fn instance() -> Result<Arc<RwLock<DatabaseManager>>, SQLiteError> {
        DATABASE_MANAGER
            .get_or_try_init(|| async {
                // デフォルトのデータベースパスを取得
                let default_path = get_default_database_path().ok_or_else(|| {
                    SQLiteError::ConfigurationError(
                        "Failed to get default database path".to_string(),
                    )
                })?;
                Ok(Arc::new(RwLock::new(DatabaseManager::new(default_path))))
            })
            .await
            .cloned()
    }

    /// データベース接続を取得（初回接続時は自動的に初期化）
    pub async fn get_connection(&self) -> Result<&DatabaseConnection, SQLiteError> {
        self.connection
            .get_or_try_init(|| async {
                // SQLiteデータベースファイルのディレクトリを作成
                if let Some(parent) = Path::new(&self.database_path).parent() {
                    tokio::fs::create_dir_all(parent).await.map_err(|e| {
                        SQLiteError::DatabaseError(format!(
                            "Failed to create database directory: {}",
                            e
                        ))
                    })?;
                }

                // 接続オプション設定
                let mut opt = ConnectOptions::new(sqlite_url(&self.database_path));
                opt.max_connections(100)
                    .min_connections(5)
                    .connect_timeout(std::time::Duration::from_secs(8))
                    .acquire_timeout(std::time::Duration::from_secs(8))
                    .idle_timeout(std::time::Duration::from_secs(8))
                    .max_lifetime(std::time::Duration::from_secs(8))
                    .sqlx_logging(false);

                // データベースに接続
                let db = Database::connect(opt).await.map_err(SQLiteError::from)?;

                // 外部キー制約を有効化（SQLiteでは接続ごとに設定が必要）
                use sea_orm::ConnectionTrait;
                db.execute_raw(sea_orm::Statement::from_string(
                    sea_orm::DatabaseBackend::Sqlite,
                    "PRAGMA foreign_keys = ON;".to_string(),
                ))
                .await
                .map_err(SQLiteError::from)?;

                // Sea-ORM Migratorでマイグレーション実行
                use sea_orm_migration::MigratorTrait;
                crate::migrator::Migrator::up(&db, None)
                    .await
                    .map_err(SQLiteError::from)?;

                Ok(db)
            })
            .await
    }

    /// データベース接続を閉じる
    pub async fn close(&self) -> Result<(), sea_orm::DbErr> {
        // OncelCellから取得した値は共有参照なので、closeは呼び出さない
        // 実際のアプリケーションでは、アプリケーション終了時に自動的にクリーンアップされる
        Ok(())
    }
}

/// ファイルパスから SQLite の接続文字列を作る。
///
/// `sqlite://` ではなく `sqlite:` に続けてパスを置く。sea-orm は接続前に文字列を URL として検査し、
/// url 2.5.9 以降は `sqlite://C:\...` の `C:` を「ホスト C と空のポート」と読んで拒むため
/// （Windows のパスで接続できなくなる）。sqlx はどちらの接頭辞も外し、最初の `?` までを
/// パーセントデコードしてファイル名にするので、パスに含まれうる `%` `?` `#` だけをエスケープする。
fn sqlite_url(database_path: &str) -> String {
    let mut url = String::with_capacity(database_path.len() + 16);
    url.push_str("sqlite:");
    for c in database_path.chars() {
        match c {
            '%' => url.push_str("%25"),
            '?' => url.push_str("%3F"),
            '#' => url.push_str("%23"),
            _ => url.push(c),
        }
    }
    url.push_str("?mode=rwc");
    url
}

/// デフォルトデータベースパスを取得
fn get_default_database_path() -> Option<String> {
    // ユーザーディレクトリ内のアプリデータディレクトリを使用
    if let Some(home_dir) = dirs::data_dir() {
        let app_data_dir = home_dir.join("flequit");
        let db_path = app_data_dir.join("database.sqlite");
        return Some(db_path.to_string_lossy().to_string());
    }

    None
}

/// TransactionManagerトレイトの実装
///
/// DatabaseManagerがトランザクション管理機能を提供します。
/// Facade層でトランザクションを開始・コミット・ロールバックする際に使用されます。
#[async_trait]
impl TransactionManager for DatabaseManager {
    type Transaction = DatabaseTransaction;

    async fn begin(&self) -> Result<Self::Transaction, RepositoryError> {
        let db = self.get_connection().await.map_err(RepositoryError::from)?;

        db.begin()
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))
    }

    async fn commit(&self, txn: Self::Transaction) -> Result<(), RepositoryError> {
        txn.commit()
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))
    }

    async fn rollback(&self, txn: Self::Transaction) -> Result<(), RepositoryError> {
        txn.rollback()
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))
    }
}

#[cfg(test)]
mod tests {
    use super::sqlite_url;
    use sea_orm::sqlx::sqlite::SqliteConnectOptions;
    use std::path::Path;

    #[test]
    fn a_path_becomes_a_url_both_sea_orm_and_sqlx_accept() {
        for path in [
            r"C:\データ\山田 太郎\flequit\database.sqlite",
            r"D:\a\flequit\crates\flequit-testing\../..\.tmp/tests\x\flequit.sqlite",
            r"\\server\share\flequit\database.sqlite",
            "/var/lib/flequit/database.sqlite",
            "/tmp/100% done/is it?/#1.sqlite",
        ] {
            let url = sqlite_url(path);
            // What `sea_orm::Database::connect` checks before connecting.
            assert!(url::Url::parse(&url).is_ok(), "{url}");
            let options: SqliteConnectOptions = url.parse().expect("sqlx parses the url");
            assert_eq!(options.get_filename(), Path::new(path), "{url}");
        }
    }
}
