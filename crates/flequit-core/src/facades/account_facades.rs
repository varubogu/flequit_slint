use crate::InfrastructureRepositoriesTrait;
use crate::services::{account_service, own_user_service};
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

/// 登録した②と、プロジェクトごとの「自分」。登録が無ければ `None`
pub async fn load_own_users<R>(
    repositories: &R,
) -> Result<Option<own_user_service::OwnUsers>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    own_user_service::load_own_users(repositories).await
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

// --- 同期フォルダ（docs/ja/develop/design/data/folder-sync.md） ---

pub use crate::services::folder_sync_service::FolderSyncStatus;

pub async fn folder_sync_status<R>(repositories: &R) -> Result<FolderSyncStatus, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::status(repositories).await
}

pub async fn set_sync_folder<R>(
    repositories: &R,
    folder: Option<std::path::PathBuf>,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::set_sync_folder(repositories, folder).await
}

pub async fn sync_folder_now<R>(
    repositories: &R,
    manual_projects: &std::collections::HashSet<flequit_model::types::id_types::ProjectId>,
    manual_run: bool,
) -> Result<crate::ports::folder_sync::FolderSyncReport, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::sync_now(repositories, manual_projects, manual_run).await
}

pub async fn folder_users<R>(
    repositories: &R,
    folder: &std::path::Path,
) -> Result<Vec<crate::ports::folder_sync::FolderUser>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::folder_users(repositories, folder).await
}

pub async fn join_folder_user<R, S>(
    repositories: &R,
    store: &S,
    folder: std::path::PathBuf,
    user_id: &UserId,
    device_name: &str,
) -> Result<String, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: crate::ports::signing::SecretStore,
{
    crate::services::folder_sync_service::join_folder_user(
        repositories,
        store,
        folder,
        user_id,
        device_name,
    )
    .await
}

pub async fn pending_devices<R>(
    repositories: &R,
) -> Result<Vec<crate::ports::folder_sync::PendingDevice>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::pending_devices(repositories).await
}

pub async fn approve_device<R>(
    repositories: &R,
    device_id: &flequit_model::types::id_types::DeviceId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::approve_device(repositories, device_id).await
}

pub async fn reject_device<R>(
    repositories: &R,
    device_id: &flequit_model::types::id_types::DeviceId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::reject_device(repositories, device_id).await
}

pub async fn approve_with_recovery<R>(
    repositories: &R,
    recovery_code: &str,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::approve_with_recovery(repositories, recovery_code).await
}

pub async fn device_keys<R>(
    repositories: &R,
) -> Result<Vec<crate::ports::signing::DeviceKey>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::device_keys(repositories).await
}

pub async fn revoke_device<R>(repositories: &R, key_id: &str) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::revoke_device(repositories, key_id).await
}

pub fn quarantined_changes<R>(
    repositories: &R,
) -> Result<Vec<crate::ports::folder_sync::QuarantinedItem>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::quarantined(repositories)
}

pub fn discard_quarantined_changes<R>(repositories: &R) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::discard_quarantined(repositories)
}

/// 同期フォルダで送るプロジェクト（既定の②が所有するもの）
pub async fn sync_folder_projects<R>(
    repositories: &R,
) -> Result<Vec<(flequit_model::types::id_types::ProjectId, String)>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    crate::services::folder_sync_service::folder_projects(repositories).await
}
