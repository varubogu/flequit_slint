//! ①に②を登録した記録
//!
//! - `accounts.users`: 登録の一覧（JSON の配列）。①も登録も端末の外へ同期せず件数も少ないため、
//!   別のテーブルにせず①の中に持つ
//!
//! 既存の①は空の一覧で始まり、旧項目（`user_id` / `provider` / `email`）からの移し替えは
//! 起動時の初期化（`flequit-core::services::initialization_service`）が行う。
//! Automerge にも同じ値を書くため、SQL ではなくリポジトリを通す。
//!
//! 設計: `docs/ja/develop/design/data/authentication.md`

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, TransactionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &["ALTER TABLE accounts ADD COLUMN users TEXT NOT NULL DEFAULT '[]'"];

const DOWN: &[&str] = &["ALTER TABLE accounts DROP COLUMN users"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, DOWN).await
    }
}

/// 途中で止まっても次の起動でやり直せるよう、1 つのトランザクションで行う
async fn run(manager: &SchemaManager<'_>, statements: &[&str]) -> Result<(), DbErr> {
    let txn = manager.get_connection().begin().await?;
    for statement in statements {
        txn.execute_unprepared(statement).await?;
    }
    txn.commit().await
}

#[cfg(test)]
mod tests {
    use sea_orm_migration::MigratorTrait;
    use sea_orm_migration::sea_orm::{ConnectionTrait, Database, DbBackend, Statement};

    use crate::migrator::Migrator;

    #[tokio::test]
    async fn existing_accounts_start_with_no_registration() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        // 直前（000005）まで当てる
        Migrator::up(&db, Some(5)).await.unwrap();
        let now = "2026-12-01T00:00:00Z";
        db.execute_unprepared(&format!(
            "INSERT INTO accounts (id, user_id, provider, is_active, created_at, updated_at, deleted, updated_by) \
             VALUES ('a1', 'u1', 'local', TRUE, '{now}', '{now}', FALSE, 'u1')"
        ))
        .await
        .unwrap();

        Migrator::up(&db, None).await.unwrap();

        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT users FROM accounts WHERE id = 'a1'",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<String>("", "users").unwrap(), "[]");

        // このマイグレーションより後に足されたものも含めて、000005 まで戻す
        let later = Migrator::migrations().len() as u32 - 5;
        Migrator::down(&db, Some(later)).await.unwrap();
        assert!(
            db.execute_unprepared("SELECT users FROM accounts")
                .await
                .is_err()
        );
    }
}
