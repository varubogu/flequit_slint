use crate::InfrastructureRepositoriesTrait;
use crate::services::account_service;
use flequit_model::models::accounts::account::{Account, PartialAccount};
use flequit_model::types::id_types::{AccountId, UserId};
use flequit_types::errors::service_error::ServiceError;

pub async fn create_account<R>(
    repositories: &R,
    account: &Account,
    user_id: &UserId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match account_service::create_account(repositories, account, user_id).await {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn get_account<R>(
    repositories: &R,
    id: &AccountId,
) -> Result<Option<Account>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match account_service::get_account(repositories, id).await {
        Ok(Some(account)) => Ok(Some(account)),
        Ok(None) => Ok(None),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn update_account<R>(
    repositories: &R,
    account_id: &AccountId,
    patch: &PartialAccount,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match account_service::update_account(repositories, account_id, patch).await {
        Ok(changed) => Ok(changed),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

pub async fn delete_account<R>(repositories: &R, id: &AccountId) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match account_service::delete_account(repositories, id).await {
        Ok(_) => Ok(true),
        Err(ServiceError::ValidationError(message)) => Err(ServiceError::ValidationError(message)),
        Err(error) => Err(error),
    }
}

/// 現在の①に登録した②を、表示する順に返す
pub async fn list_registered_users<R>(
    repositories: &R,
) -> Result<Vec<account_service::RegisteredUser>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    account_service::list_registered_users(repositories).await
}

/// 現在の①に登録した②の表示名を変える
pub async fn rename_registered_user<R>(
    repositories: &R,
    user_id: &UserId,
    display_name: &str,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    account_service::rename_registered_user(repositories, user_id, display_name).await
}
