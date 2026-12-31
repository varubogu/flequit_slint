//! プロジェクトのタスクを読み、木にする
//!
//! 木の組み立て（親の無いタスクや循環の扱いを含む）は [`flequit_query::tree`]。

use std::collections::HashMap;

use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::types::id_types::{ProjectId, RecurrenceRuleId, TaskId};
use flequit_query::tree::{ProjectTasks, assemble, to_tree};
use flequit_repository::project_relation_repository_trait::ProjectRelationRepository;
use flequit_repository::repositories::project_repository_trait::ProjectRepository;
use flequit_types::errors::service_error::ServiceError;

use crate::InfrastructureRepositoriesTrait;
use crate::services::task_list_service;

/// プロジェクトのタスクリストとタスクを読み、木に組み立てる
pub async fn load_project_tasks<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<ProjectTasks, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let task_lists = task_list_service::list_task_lists(repositories, project_id).await?;
    let tasks = repositories.tasks().find_all(project_id).await?;

    let rules: HashMap<RecurrenceRuleId, RecurrenceRule> = repositories
        .recurrence_rules()
        .find_all(project_id)
        .await?
        .into_iter()
        .map(|rule| (rule.id, rule))
        .collect();
    let mut relations = repositories.task_recurrences().find_all(project_id).await?;
    // 旧データに重複がある場合も、最新の関連付けが残るよう古い順に入れる
    relations.sort_by_key(|relation| relation.updated_at);
    let rule_of: HashMap<TaskId, RecurrenceRuleId> = relations
        .into_iter()
        .map(|relation| (relation.task_id, relation.recurrence_rule_id))
        .collect();

    let trees = tasks
        .into_iter()
        .map(|task| {
            let rule = rule_of.get(&task.id).and_then(|id| rules.get(id)).cloned();
            to_tree(task, rule)
        })
        .collect();
    Ok(assemble(task_lists, trees))
}
