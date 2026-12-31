//! 習慣の記録
//!
//! - `tasks.do_start_date` / `tasks.do_end_date`: 実績の日時（これまで Automerge にだけあった）
//! - `tasks.series_id`: 繰り返しの系列 ID（最初の回のタスク ID）。その回を消しても残すため外部キーは付けない
//! - `tasks.is_habit`: 「習慣」として記録するか
//!
//! 既存の完了済みの回は系列も完了した時刻も分からないため、NULL のままにする。
//!
//! 設計: `docs/ja/develop/design/ui/page/main/habit.md`

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, TransactionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    "ALTER TABLE tasks ADD COLUMN do_start_date TIMESTAMP",
    "ALTER TABLE tasks ADD COLUMN do_end_date TIMESTAMP",
    "ALTER TABLE tasks ADD COLUMN series_id VARCHAR",
    "ALTER TABLE tasks ADD COLUMN is_habit BOOLEAN NOT NULL DEFAULT FALSE",
];

const DOWN: &[&str] = &[
    "ALTER TABLE tasks DROP COLUMN is_habit",
    "ALTER TABLE tasks DROP COLUMN series_id",
    "ALTER TABLE tasks DROP COLUMN do_end_date",
    "ALTER TABLE tasks DROP COLUMN do_start_date",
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
    async fn existing_tasks_are_not_habits_and_have_no_record() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        // 直前（000004）まで当てる
        Migrator::up(&db, Some(4)).await.unwrap();
        let now = "2026-12-01T00:00:00Z";
        db.execute_unprepared(&format!(
            "INSERT INTO projects (id, name, order_index, is_archived, created_at, updated_at, updated_by) \
             VALUES ('p1', 'Project', 0, FALSE, '{now}', '{now}', 'u1')"
        ))
        .await
        .unwrap();
        db.execute_unprepared(&format!(
            "INSERT INTO tasks (project_id, id, title, status, order_index, created_at, updated_at, updated_by) \
             VALUES ('p1', 't1', 'Done', 'completed', 0, '{now}', '{now}', 'u1')"
        ))
        .await
        .unwrap();

        Migrator::up(&db, None).await.unwrap();

        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT do_end_date, series_id, is_habit FROM tasks WHERE id = 't1'",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row.try_get::<Option<String>>("", "do_end_date").unwrap(),
            None
        );
        assert_eq!(
            row.try_get::<Option<String>>("", "series_id").unwrap(),
            None
        );
        assert!(!row.try_get::<bool>("", "is_habit").unwrap());

        // このマイグレーションより後に足されたものも含めて、000004 まで戻す
        let later = Migrator::migrations().len() as u32 - 4;
        Migrator::down(&db, Some(later)).await.unwrap();
        assert!(
            db.execute_unprepared("SELECT is_habit FROM tasks")
                .await
                .is_err()
        );
    }
}
