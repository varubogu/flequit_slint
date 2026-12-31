//! Sea-ORM Migration
//!
//! マイグレーションファイルの管理と実行

use sea_orm_migration::prelude::*;

mod m20250101_000001_initial_schema;
mod m20260906_000002_task_reminders;
mod m20260920_000003_automerge_sync_queue;
mod m20261001_000004_task_hierarchy;
mod m20261219_000005_task_habits;
mod m20261220_000006_account_users;
mod m20261221_000007_user_signing_keys;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20250101_000001_initial_schema::Migration),
            Box::new(m20260906_000002_task_reminders::Migration),
            Box::new(m20260920_000003_automerge_sync_queue::Migration),
            Box::new(m20261001_000004_task_hierarchy::Migration),
            Box::new(m20261219_000005_task_habits::Migration),
            Box::new(m20261220_000006_account_users::Migration),
            Box::new(m20261221_000007_user_signing_keys::Migration),
        ]
    }
}
