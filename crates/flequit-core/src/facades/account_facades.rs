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

/// 既定の②の署名の鍵の状態
pub async fn signing_status<R>(
    repositories: &R,
) -> Result<account_service::SigningStatus, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    account_service::signing_status(repositories).await
}

/// 既定の②の署名の鍵を作り、署名を始める。復旧鍵はこの戻り値でしか得られない
pub async fn set_up_signing<R, S>(
    repositories: &R,
    store: &S,
) -> Result<account_service::SigningSetup, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: crate::ports::signing::SecretStore,
{
    account_service::set_up_signing(repositories, store).await
}

/// 鍵があれば変更への署名を始める（起動時に呼ぶ）
pub async fn activate_signing<R, S>(repositories: &R, store: &S) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: crate::ports::signing::SecretStore,
{
    account_service::activate_signing(repositories, store).await
}
