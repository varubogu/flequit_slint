use crate::InfrastructureRepositoriesTrait;
use crate::services::initialization_service;
use flequit_model::models::accounts::account::Account;
use flequit_model::models::task_projects::project::ProjectTree;
use flequit_types::errors::service_error::ServiceError;

pub async fn load_current_account<R>(repositories: &R) -> Result<Option<Account>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    initialization_service::load_current_account(repositories).await
}

pub async fn load_all_project_trees<R>(repositories: &R) -> Result<Vec<ProjectTree>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    initialization_service::load_all_project_trees(repositories).await
}

pub async fn load_all_account<R>(repositories: &R) -> Result<Vec<Account>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    initialization_service::load_all_account(repositories).await
}
