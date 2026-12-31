//! 繰り返し関連サービス
//!
//! このモジュールは繰り返しルールとタスク関連付けの
//! ビジネスロジックを処理します。調整と詳細は、ルールの一部として保存されます。

use crate::InfrastructureRepositoriesTrait;
use crate::ports::infrastructure_repositories::ProjectWrite;
use crate::services::task_service;
use chrono::{DateTime, Utc};
use flequit_model::models::task_projects::{
    recurrence_rule::{PartialRecurrenceRule, RecurrenceRule},
    task::{PartialTask, Task},
    task_recurrence::TaskRecurrence,
};
use flequit_model::types::id_types::{ProjectId, RecurrenceRuleId, TaskId, UserId};
use flequit_repository::repositories::project_patchable_trait::ProjectPatchable;
use flequit_repository::repositories::project_relation_repository_trait::ProjectRelationRepository;
use flequit_repository::repositories::project_repository_trait::ProjectRepository;
use flequit_types::errors::service_error::ServiceError;

// Command models are not available in core layer - using domain models directly

// =============================================================================
// 繰り返しルール関連サービス
// =============================================================================

fn validate_rule(rule: &RecurrenceRule) -> Result<(), ServiceError> {
    if rule.interval <= 0 {
        return Err(ServiceError::ValidationError(
            "繰り返し間隔は1以上である必要があります".to_string(),
        ));
    }

    // max_occurrencesが指定されている場合、正の値である必要がある
    if let Some(max) = rule.max_occurrences
        && max <= 0
    {
        return Err(ServiceError::ValidationError(
            "最大回数は1以上である必要があります".to_string(),
        ));
    }

    Ok(())
}

/// 繰り返しルールを作成します。
pub async fn create_recurrence_rule<R>(
    repositories: &R,
    project_id: &ProjectId,
    rule: RecurrenceRule,
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    validate_rule(&rule)?;

    let now = Utc::now();
    repositories
        .recurrence_rules()
        .save(project_id, &rule, user_id, &now)
        .await
        .map_err(ServiceError::Repository)?;

    Ok(())
}

/// 繰り返しルールを取得します。
pub async fn get_recurrence_rule<R>(
    repositories: &R,
    project_id: &ProjectId,
    rule_id: &str,
) -> Result<Option<RecurrenceRule>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let rule = repositories
        .recurrence_rules()
        .find_by_id(project_id, &RecurrenceRuleId::from(rule_id.to_string()))
        .await
        .map_err(ServiceError::Repository)?;

    Ok(rule)
}

/// すべての繰り返しルールを取得します。
pub async fn get_all_recurrence_rules<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<Vec<RecurrenceRule>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let rules = repositories
        .recurrence_rules()
        .find_all(project_id)
        .await
        .map_err(ServiceError::Repository)?;
    Ok(rules)
}

/// 繰り返しルールを更新します。
pub async fn update_recurrence_rule<R>(
    repositories: &R,
    project_id: &ProjectId,
    rule_id: &RecurrenceRuleId,
    patch: &PartialRecurrenceRule,
    user_id: &UserId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let now = Utc::now();
    Ok(repositories
        .recurrence_rules()
        .patch(project_id, rule_id, patch, user_id, &now)
        .await?)
}

/// 繰り返しルールを削除します。
pub async fn delete_recurrence_rule<R>(
    repositories: &R,
    project_id: &ProjectId,
    rule_id: &str,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    repositories
        .recurrence_rules()
        .delete(project_id, &RecurrenceRuleId::from(rule_id.to_string()))
        .await
        .map_err(ServiceError::Repository)?;

    Ok(())
}

// =============================================================================
// タスク繰り返し関連付けサービス
// =============================================================================

/// タスクに繰り返しルールを関連付けます。
pub async fn create_task_recurrence<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    recurrence_rule_id: &RecurrenceRuleId,
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let now = Utc::now();

    // タスク・繰り返しルール関連付けを保存
    repositories
        .task_recurrences()
        .add(project_id, task_id, recurrence_rule_id, user_id, &now)
        .await
        .map_err(ServiceError::Repository)?;

    Ok(())
}

/// タスクの繰り返しを保存します。
///
/// ルールは自分の ID で上書きするため、編集したルールは関連を保ったまま置き換わる。
/// まだタスクに付いていないルールは `associate` で関連付ける。
pub async fn set_recurrence<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    rule: RecurrenceRule,
    associate: bool,
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    validate_rule(&rule)?;
    let rule_id = rule.id;
    let mut writes = vec![ProjectWrite::SaveRecurrenceRule(Box::new(rule))];
    if associate {
        writes.push(ProjectWrite::SetTaskRecurrence {
            task_id: *task_id,
            rule_id,
        });
    }
    repositories
        .write_transactionally(project_id, writes, user_id, &Utc::now())
        .await?;
    Ok(())
}

/// タスクの繰り返しを外し、ルールも消します。
pub async fn clear_recurrence<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    rule_id: Option<RecurrenceRuleId>,
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let mut writes = vec![ProjectWrite::ClearTaskRecurrence(*task_id)];
    writes.extend(rule_id.map(ProjectWrite::DeleteRecurrenceRule));
    repositories
        .write_transactionally(project_id, writes, user_id, &Utc::now())
        .await?;
    Ok(())
}

/// 繰り返すタスクに `patch`（完了）を当て、次の回を作ってルールを引き継ぎます。
///
/// `next` は次の回のタスクとその子孫で、親が子より先。先頭がルールを受け取る。
/// 完了したタスクからは関連を外すため、1 つのルールを 2 つのタスクが共有することはない。
pub async fn complete_and_hand_over<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    patch: &PartialTask,
    next: &[Task],
    rule: RecurrenceRule,
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    validate_rule(&rule)?;
    let Some(successor) = next.first() else {
        return Err(ServiceError::ValidationError(
            "The next occurrence has no task".to_string(),
        ));
    };
    let now = Utc::now();
    let mut writes = plan_status_change(repositories, project_id, task_id, patch, now).await?;
    writes.extend(task_service::plan_creation(repositories, project_id, next).await?);
    let rule_id = rule.id;
    writes.extend([
        ProjectWrite::ClearTaskRecurrence(*task_id),
        ProjectWrite::SaveRecurrenceRule(Box::new(rule)),
        ProjectWrite::SetTaskRecurrence {
            task_id: successor.id,
            rule_id,
        },
    ]);
    repositories
        .write_transactionally(project_id, writes, user_id, &now)
        .await?;
    Ok(())
}

/// [`complete_and_hand_over`] を取り消します。
///
/// タスクに `patch`（完了の取り消し）を当て、次の回を子孫ごと消して、ルールを引き継ぐ前の内容で戻す。
pub async fn reopen_and_withdraw<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    patch: &PartialTask,
    successor_id: &TaskId,
    rule: RecurrenceRule,
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    validate_rule(&rule)?;
    let now = Utc::now();
    let rule_id = rule.id;
    let mut writes = plan_status_change(repositories, project_id, task_id, patch, now).await?;
    writes.extend([
        ProjectWrite::ClearTaskRecurrence(*successor_id),
        ProjectWrite::DeleteTask(*successor_id),
        ProjectWrite::SaveRecurrenceRule(Box::new(rule)),
        ProjectWrite::SetTaskRecurrence {
            task_id: *task_id,
            rule_id,
        },
    ]);
    repositories
        .write_transactionally(project_id, writes, user_id, &now)
        .await?;
    Ok(())
}

/// 繰り返すタスクの状態の変更。タスクが無ければ、続きの書き込みもさせない
async fn plan_status_change<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    patch: &PartialTask,
    now: DateTime<Utc>,
) -> Result<Vec<ProjectWrite>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (task, changed) =
        task_service::plan_update(repositories, project_id, &[], task_id, patch, now)
            .await?
            .ok_or_else(|| ServiceError::NotFound(format!("Task not found: {task_id}")))?;
    Ok(changed
        .then(|| ProjectWrite::SaveTask(Box::new(task)))
        .into_iter()
        .collect())
}

/// タスクIDによる繰り返し関連付けを取得します。
pub async fn get_task_recurrence_by_task_id<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
) -> Result<Option<TaskRecurrence>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    // 過去データに重複した関連付けがあっても、画面表示と同じ最新ルールを取得する。
    let relations = repositories
        .task_recurrences()
        .find_relations(project_id, task_id)
        .await
        .map_err(ServiceError::Repository)?;

    Ok(relations
        .into_iter()
        .max_by_key(|relation| relation.updated_at))
}

/// タスクの繰り返し関連付けを削除します。
pub async fn delete_task_recurrence<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    repositories
        .task_recurrences()
        .remove_all(project_id, task_id)
        .await
        .map_err(ServiceError::Repository)?;

    Ok(())
}
