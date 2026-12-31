//! 複数の書き込みを 1 トランザクションで行う

use chrono::{DateTime, Utc};
use flequit_core::ports::infrastructure_repositories::ProjectWrite;
use flequit_infrastructure_sqlite::infrastructure::local_sqlite_repositories::LocalSqliteRepositories;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use sea_orm::DatabaseTransaction;

use super::super::InfrastructureRepositories;
use super::task;
use crate::automerge_sync::{AutomergeChange, ProjectChange, RelationChange, TrashChange};

pub(super) async fn write(
    repositories: &InfrastructureRepositories,
    project_id: &ProjectId,
    writes: Vec<ProjectWrite>,
    user_id: &UserId,
    timestamp: &DateTime<Utc>,
) -> Result<(), RepositoryError> {
    if writes.is_empty() {
        return Ok(());
    }
    let sqlite_repositories = repositories.sqlite()?;
    let sqlite_guard = sqlite_repositories.read().await;
    let changes = writes
        .iter()
        .map(|write| change_of(write, *project_id, *user_id, *timestamp))
        .collect();
    let txn = repositories.sync_queue()?.begin(changes).await?;

    let mut sqlite_result = Ok(());
    for write in &writes {
        sqlite_result = write_one(
            &sqlite_guard,
            txn.txn(),
            project_id,
            write,
            user_id,
            timestamp,
        )
        .await;
        if sqlite_result.is_err() {
            break;
        }
    }
    drop(sqlite_guard);

    txn.finish(sqlite_result).await
}

/// 同じ書き込みを Automerge へ反映する変更
fn change_of(
    write: &ProjectWrite,
    project_id: ProjectId,
    user_id: UserId,
    timestamp: DateTime<Utc>,
) -> AutomergeChange {
    match write {
        ProjectWrite::SaveTask(task) => AutomergeChange::Task(Box::new(ProjectChange::Save {
            project_id,
            entity: task.as_ref().clone(),
            user_id,
            timestamp,
        })),
        ProjectWrite::DeleteTask(task_id) => AutomergeChange::Trash(TrashChange::DeleteTask {
            project_id,
            task_id: *task_id,
            user_id,
            timestamp,
        }),
        ProjectWrite::SaveTag(tag) => AutomergeChange::Tag(ProjectChange::Save {
            project_id,
            entity: tag.clone(),
            user_id,
            timestamp,
        }),
        ProjectWrite::AddTaskTag { task_id, tag_id } => {
            AutomergeChange::TaskTag(RelationChange::Add {
                project_id,
                parent_id: *task_id,
                child_id: *tag_id,
                user_id,
                timestamp,
            })
        }
        ProjectWrite::AddTaskAssignment { task_id, assignee } => {
            AutomergeChange::TaskAssignment(RelationChange::Add {
                project_id,
                parent_id: *task_id,
                child_id: *assignee,
                user_id,
                timestamp,
            })
        }
        ProjectWrite::SaveRecurrenceRule(rule) => {
            AutomergeChange::RecurrenceRule(ProjectChange::Save {
                project_id,
                entity: rule.as_ref().clone(),
                user_id,
                timestamp,
            })
        }
        ProjectWrite::DeleteRecurrenceRule(id) => {
            AutomergeChange::RecurrenceRule(ProjectChange::Delete {
                project_id,
                id: *id,
            })
        }
        ProjectWrite::SetTaskRecurrence { task_id, rule_id } => {
            AutomergeChange::TaskRecurrence(RelationChange::Add {
                project_id,
                parent_id: *task_id,
                child_id: *rule_id,
                user_id,
                timestamp,
            })
        }
        ProjectWrite::ClearTaskRecurrence(task_id) => {
            AutomergeChange::TaskRecurrence(RelationChange::RemoveAll {
                project_id,
                parent_id: *task_id,
            })
        }
    }
}

async fn write_one(
    sqlite: &LocalSqliteRepositories,
    txn: &DatabaseTransaction,
    project_id: &ProjectId,
    write: &ProjectWrite,
    user_id: &UserId,
    timestamp: &DateTime<Utc>,
) -> Result<(), RepositoryError> {
    match write {
        ProjectWrite::SaveTask(task) => {
            sqlite
                .tasks()
                .save_with_txn(txn, project_id, task, user_id, timestamp)
                .await
        }
        ProjectWrite::DeleteTask(id) => task::delete_with_txn(sqlite, txn, project_id, id).await,
        ProjectWrite::SaveTag(tag) => {
            sqlite
                .tags()
                .save_with_txn(txn, project_id, tag, user_id, timestamp)
                .await
        }
        ProjectWrite::AddTaskTag { task_id, tag_id } => {
            sqlite
                .task_tags
                .add_relation_with_txn(txn, project_id, task_id, tag_id)
                .await
        }
        ProjectWrite::AddTaskAssignment { task_id, assignee } => {
            sqlite
                .task_assignments()
                .add_assignment_with_txn(txn, project_id, task_id, assignee)
                .await
        }
        ProjectWrite::SaveRecurrenceRule(rule) => {
            sqlite
                .recurrence_rules
                .save_with_txn(txn, project_id, rule, user_id, timestamp)
                .await
        }
        ProjectWrite::DeleteRecurrenceRule(id) => {
            sqlite
                .recurrence_rules
                .delete_with_txn(txn, project_id, id)
                .await
        }
        ProjectWrite::SetTaskRecurrence { task_id, rule_id } => {
            sqlite
                .task_recurrences
                .add_with_txn(txn, project_id, task_id, rule_id, user_id, timestamp)
                .await
        }
        ProjectWrite::ClearTaskRecurrence(task_id) => {
            sqlite
                .task_recurrences
                .remove_all_with_txn(txn, project_id, task_id)
                .await
        }
    }
}
