//! 繰り返し関連ファサード
//!
//! このモジュールは繰り返しルールとタスク関連付けの
//! Service層とのインターフェースを提供します。

use crate::InfrastructureRepositoriesTrait;
use crate::services::recurrence_service;
use flequit_model::{
    models::task_projects::{
        recurrence_rule::{PartialRecurrenceRule, RecurrenceRule},
        task::{PartialTask, Task},
        task_recurrence::TaskRecurrence,
    },
    types::id_types::{ProjectId, RecurrenceRuleId, TaskId, UserId},
};
use flequit_types::errors::service_error::ServiceError;

// =============================================================================
// 繰り返しルール関連ファサード
// =============================================================================

/// 繰り返しルールを作成します。
pub async fn create_recurrence_rule<R>(
    repositories: &R,
    project_id: &ProjectId,
    rule: RecurrenceRule,
    user_id: &UserId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match recurrence_service::create_recurrence_rule(repositories, project_id, rule, user_id).await
    {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

/// 繰り返しルールを取得します。
pub async fn get_recurrence_rule<R>(
    repositories: &R,
    project_id: &ProjectId,
    rule_id: String,
) -> Result<Option<RecurrenceRule>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match recurrence_service::get_recurrence_rule(repositories, project_id, &rule_id).await {
        Ok(rule) => Ok(rule),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

/// すべての繰り返しルールを取得します。
pub async fn get_all_recurrence_rules<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<Vec<RecurrenceRule>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match recurrence_service::get_all_recurrence_rules(repositories, project_id).await {
        Ok(rules) => Ok(rules),
        Err(error) => Err(error),
    }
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
    match recurrence_service::update_recurrence_rule(
        repositories,
        project_id,
        rule_id,
        patch,
        user_id,
    )
    .await
    {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

/// 繰り返しルールを削除します。
pub async fn delete_recurrence_rule<R>(
    repositories: &R,
    project_id: &ProjectId,
    rule_id: String,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match recurrence_service::delete_recurrence_rule(repositories, project_id, &rule_id).await {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

// =============================================================================
// タスク繰り返し関連付けファサード
// =============================================================================

/// タスクに繰り返しルールを関連付けます。
pub async fn create_task_recurrence<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    recurrence_rule_id: &RecurrenceRuleId,
    user_id: &UserId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match recurrence_service::create_task_recurrence(
        repositories,
        project_id,
        task_id,
        recurrence_rule_id,
        user_id,
    )
    .await
    {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

/// タスクの繰り返しを保存する。途中で失敗したら何も変わらない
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
    recurrence_service::set_recurrence(repositories, project_id, task_id, rule, associate, user_id)
        .await
}

/// タスクの繰り返しを外し、ルールも消す。途中で失敗したら何も変わらない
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
    recurrence_service::clear_recurrence(repositories, project_id, task_id, rule_id, user_id).await
}

/// 繰り返すタスクを完了にし、次の回を作ってルールを引き継ぐ。途中で失敗したら何も変わらない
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
    recurrence_service::complete_and_hand_over(
        repositories,
        project_id,
        task_id,
        patch,
        next,
        rule,
        user_id,
    )
    .await
}

/// 完了を取り消し、作った次の回を取り下げる。途中で失敗したら何も変わらない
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
    recurrence_service::reopen_and_withdraw(
        repositories,
        project_id,
        task_id,
        patch,
        successor_id,
        rule,
        user_id,
    )
    .await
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
    match recurrence_service::get_task_recurrence_by_task_id(repositories, project_id, task_id)
        .await
    {
        Ok(task_recurrence) => Ok(task_recurrence),
        Err(error) => Err(error),
    }
}

/// タスクの繰り返し関連付けを削除します。
pub async fn delete_task_recurrence<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match recurrence_service::delete_task_recurrence(repositories, project_id, task_id).await {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}
