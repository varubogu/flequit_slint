use tracing::info;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::infrastructure_repositories::ProjectWrite;
use crate::services::{tag_service, task_service, task_tag_service};
use chrono::{DateTime, Utc};
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::{PartialTask, Task};
use flequit_model::models::task_projects::task_tag::TaskTag;
use flequit_model::types::id_types::{ProjectId, TagId, TaskId, UserId};
use flequit_types::errors::service_error::ServiceError;
use uuid::Uuid;

pub async fn create_task<R>(
    repositories: &R,
    project_id: &ProjectId,
    task: &Task,
    user_id: &UserId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_service::create_task(repositories, project_id, task, user_id).await {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn get_task<R>(
    repositories: &R,
    project_id: &ProjectId,
    id: &TaskId,
) -> Result<Option<Task>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    info!("get_task called with id: {}", id);
    match task_service::get_task(repositories, project_id, id).await {
        Ok(t) => Ok(t),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn search_tasks<R>(
    repositories: &R,
    project_id: &ProjectId,
    condition: &task_service::TaskSearchCondition,
) -> Result<Vec<Task>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_service::search_tasks(repositories, project_id, condition).await {
        Ok(tasks) => Ok(tasks),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

/// 複数のタスクを部分更新する。1 つでも失敗したら、どのタスクも変わらない
pub async fn update_tasks<R>(
    repositories: &R,
    project_id: &ProjectId,
    updates: &[(TaskId, PartialTask)],
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    task_service::update_tasks(repositories, project_id, updates, user_id).await
}

/// タスクを、タグと担当者ごとまとめて作る。1 つでも失敗したら、何も作らない
pub async fn create_tasks<R>(
    repositories: &R,
    project_id: &ProjectId,
    tasks: &[Task],
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    task_service::create_tasks(repositories, project_id, tasks, user_id).await
}

pub async fn update_task<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    patch: &PartialTask,
    user_id: &UserId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_service::update_task(repositories, project_id, task_id, patch, user_id).await {
        Ok(changed) => Ok(changed),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn delete_task<R>(
    repositories: &R,
    project_id: &ProjectId,
    id: &TaskId,
    user_id: &UserId,
    timestamp: &DateTime<Utc>,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    repositories
        .delete_task_transactionally(project_id, id, user_id, timestamp)
        .await?;
    Ok(true)
}

pub async fn restore_task<R>(
    repositories: &R,
    project_id: &ProjectId,
    id: &TaskId,
    user_id: &UserId,
    timestamp: &DateTime<Utc>,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    repositories
        .restore_task_transactionally(project_id, id, user_id, timestamp)
        .await?;
    Ok(true)
}

/// TaskTag facades (moved from tagging_facades.rs)
pub async fn add_task_tag_relation<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    tag_id: &TagId,
    user_id: &UserId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_tag_service::add_task_tag_relation(
        repositories,
        project_id,
        task_id,
        tag_id,
        user_id,
    )
    .await
    {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

// 名前から作成/取得し、紐づけを原子的に行う
pub async fn add_task_tag<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    tag_name: &str,
    user_id: &UserId,
) -> Result<Tag, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    // 1) 既存タグ検索（完全一致）
    let existing = tag_service::list_tags(repositories, project_id)
        .await?
        .into_iter()
        .find(|tag| tag.name == tag_name);

    if let Some(tag) = existing {
        task_tag_service::add_task_tag_relation(
            repositories,
            project_id,
            task_id,
            &tag.id,
            user_id,
        )
        .await?;
        return Ok(tag);
    }

    // 2) 無ければ作成して関連付ける。付けられなければ、タグも残さない
    if task_service::get_task(repositories, project_id, task_id)
        .await?
        .is_none()
    {
        return Err(ServiceError::NotFound(format!("Task not found: {task_id}")));
    }
    let now = Utc::now();
    let tag = Tag {
        id: TagId::from(Uuid::new_v4()),
        name: tag_name.to_string(),
        color: None,
        order_index: None,
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: *user_id,
    };
    let writes = vec![
        ProjectWrite::SaveTag(tag.clone()),
        ProjectWrite::AddTaskTag {
            task_id: *task_id,
            tag_id: tag.id,
        },
    ];
    repositories
        .write_transactionally(project_id, writes, user_id, &now)
        .await?;
    Ok(tag)
}

pub async fn remove_task_tag_relation<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    tag_id: &TagId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_tag_service::remove_task_tag_relation(repositories, project_id, task_id, tag_id)
        .await
    {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn get_tag_ids_by_task_id<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
) -> Result<Vec<TagId>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_tag_service::get_tag_ids_by_task_id(repositories, project_id, task_id).await {
        Ok(tag_ids) => Ok(tag_ids),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn get_task_ids_by_tag_id<R>(
    repositories: &R,
    project_id: &ProjectId,
    tag_id: &TagId,
) -> Result<Vec<TaskId>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_tag_service::get_task_ids_by_tag_id(repositories, project_id, tag_id).await {
        Ok(task_ids) => Ok(task_ids),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn update_task_tag_relations<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
    tag_ids: &[TagId],
    user_id: &UserId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_tag_service::update_task_tag_relations(
        repositories,
        project_id,
        task_id,
        tag_ids,
        user_id,
    )
    .await
    {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn remove_all_task_tags_by_task_id<R>(
    repositories: &R,
    project_id: &ProjectId,
    task_id: &TaskId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_tag_service::remove_all_task_tags_by_task_id(repositories, project_id, task_id).await
    {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn remove_all_task_tags_by_tag_id<R>(
    repositories: &R,
    project_id: &ProjectId,
    tag_id: &TagId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_tag_service::remove_all_task_tags_by_tag_id(repositories, project_id, tag_id).await {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn get_all_task_tags<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<Vec<TaskTag>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match task_tag_service::get_all_task_tags(repositories, project_id).await {
        Ok(task_tags) => Ok(task_tags),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}
