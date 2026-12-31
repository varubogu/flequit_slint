//! ②の署名の鍵
//!
//! - `users.signing_root`: ②の指紋（鍵の連鎖の起点、復旧鍵の鍵 ID）
//! - `users.signing_keys`: 鍵の一覧の項目（JSON 文字列の JSON 配列）
//!
//! 既存の②は鍵を持たない（署名の鍵を作るまで空）。
//!
//! 設計: `docs/ja/develop/design/data/change-signatures.md`

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, TransactionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    "ALTER TABLE users ADD COLUMN signing_root VARCHAR",
    "ALTER TABLE users ADD COLUMN signing_keys TEXT NOT NULL DEFAULT '[]'",
];

const DOWN: &[&str] = &[
    "ALTER TABLE users DROP COLUMN signing_keys",
    "ALTER TABLE users DROP COLUMN signing_root",
];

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
    async fn existing_users_start_without_keys() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        // 直前（000006）まで当てる
        Migrator::up(&db, Some(6)).await.unwrap();
        let now = "2026-12-01T00:00:00Z";
        db.execute_unprepared(&format!(
            "INSERT INTO users (id, handle_id, display_name, is_active, created_at, updated_at, deleted, updated_by) \
             VALUES ('u1', 'me', 'Me', TRUE, '{now}', '{now}', FALSE, 'u1')"
        ))
        .await
        .unwrap();

        Migrator::up(&db, None).await.unwrap();

        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT signing_root, signing_keys FROM users WHERE id = 'u1'",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row.try_get::<Option<String>>("", "signing_root").unwrap(),
            None
        );
        assert_eq!(row.try_get::<String>("", "signing_keys").unwrap(), "[]");

        // このマイグレーションより後に足されたものも含めて、000006 まで戻す
        let later = Migrator::migrations().len() as u32 - 6;
        Migrator::down(&db, Some(later)).await.unwrap();
        assert!(
            db.execute_unprepared("SELECT signing_keys FROM users")
                .await
                .is_err()
        );
    }
}
