use chrono::{DateTime, Utc};
use flequit_infrastructure_sqlite::infrastructure::local_sqlite_repositories::LocalSqliteRepositories;
use flequit_model::types::id_types::{ProjectId, TaskId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use sea_orm::DatabaseTransaction;

use super::super::InfrastructureRepositories;
use crate::automerge_sync::{AutomergeChange, TrashChange};

pub(super) async fn delete(
    repositories: &InfrastructureRepositories,
    project_id: &ProjectId,
    task_id: &TaskId,
    user_id: &UserId,
    timestamp: &DateTime<Utc>,
) -> Result<(), RepositoryError> {
    // SQLite の削除と Automerge への論理削除の登録を 1 トランザクションで確定する。
    // Automerge への反映はワーカーが後から行う
    let sqlite_repositories = repositories.sqlite()?;
    let sqlite_guard = sqlite_repositories.read().await;
    let txn = repositories
        .sync_queue()?
        .begin(vec![AutomergeChange::Trash(TrashChange::DeleteTask {
            project_id: *project_id,
            task_id: *task_id,
            user_id: *user_id,
            timestamp: *timestamp,
        })])
        .await?;

    let sqlite_result = delete_with_txn(&sqlite_guard, txn.txn(), project_id, task_id).await;
    drop(sqlite_guard);

    txn.finish(sqlite_result).await
}

/// タスクを子孫ごと SQLite から消す
pub(super) async fn delete_with_txn(
    sqlite: &LocalSqliteRepositories,
    txn: &DatabaseTransaction,
    project_id: &ProjectId,
    task_id: &TaskId,
) -> Result<(), RepositoryError> {
    // 子孫（深い順）から消し、最後にタスク自身を消す
    let mut doomed = sqlite
        .tasks()
        .find_descendant_ids_with_txn(txn, project_id, task_id)
        .await?;
    doomed.push(*task_id);
    for id in &doomed {
        sqlite
            .task_tags
            .remove_all_by_task_id_with_txn(txn, project_id, id)
            .await?;
        sqlite
            .task_assignments()
            .remove_all_by_task_id_with_txn(txn, id)
            .await?;
        sqlite
            .task_recurrences
            .remove_all_with_txn(txn, project_id, id)
            .await?;
        sqlite.tasks().delete_with_txn(txn, project_id, id).await?;
    }
    Ok(())
}
