use chrono::Utc;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::signing::SecretStore;
use crate::services::{initialization_service, user_service};
use flequit_model::models::accounts::account::{Account, PartialAccount};
use flequit_model::models::accounts::account_user::AccountUser;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{AccountId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_types::errors::service_error::ServiceError;

pub async fn create_account<R>(
    repositories: &R,
    account: &Account,
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let mut new_data = account.clone();
    let now = Utc::now();
    new_data.created_at = now;
    new_data.updated_at = now;

    repositories
        .accounts()
        .save(&new_data, user_id, &now)
        .await?;

    Ok(())
}

pub async fn get_account<R>(
    repositories: &R,
    account_id: &AccountId,
) -> Result<Option<Account>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    Ok(repositories.accounts().find_by_id(account_id).await?)
}

pub async fn update_account<R>(
    _repositories: &R,
    _account_id: &AccountId,
    _patch: &PartialAccount,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    // TODO: Infrastructure層にpatchメソッドが実装されたら有効化
    Err(ServiceError::InternalError(
        "Account patch method is not implemented".to_string(),
    ))
}

pub async fn delete_account<R>(repositories: &R, account_id: &AccountId) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    repositories.accounts().delete(account_id).await?;
    Ok(())
}

/// ①に登録した②と、そのプロフィール
#[derive(Debug, Clone)]
pub struct RegisteredUser {
    pub registration: AccountUser,
    /// ②のプロフィール。同期前などで手元に無いときは `None`
    pub user: Option<User>,
}

/// 現在の①に登録した②を、表示する順に返す
pub async fn list_registered_users<R>(repositories: &R) -> Result<Vec<RegisteredUser>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let Some(account) = initialization_service::load_current_account(repositories).await? else {
        return Ok(Vec::new());
    };
    let mut registered = Vec::new();
    for registration in account.users_in_order() {
        let user = repositories
            .users()
            .find_by_id(&registration.user_id)
            .await?
            .filter(|user| !user.deleted);
        registered.push(RegisteredUser {
            registration: registration.clone(),
            user,
        });
    }
    Ok(registered)
}

/// 現在の①に登録した②の表示名を変える
///
/// 前後の空白は除く。空の名前と、①に登録していない②は受け付けない。
pub async fn rename_registered_user<R>(
    repositories: &R,
    user_id: &UserId,
    display_name: &str,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let display_name = display_name.trim();
    if display_name.is_empty() {
        return Err(ServiceError::ValidationError(
            "Display name must not be empty".to_string(),
        ));
    }
    let account = initialization_service::load_current_account(repositories)
        .await?
        .ok_or_else(|| ServiceError::NotFound("No current account".to_string()))?;
    if !user_service::can_edit_user_profile(&account, user_id).await {
        return Err(ServiceError::Forbidden(
            "The user is not registered to this account".to_string(),
        ));
    }
    let mut user = repositories
        .users()
        .find_by_id(user_id)
        .await?
        .filter(|user| !user.deleted)
        .ok_or_else(|| ServiceError::NotFound("User not found".to_string()))?;
    if user.display_name == display_name {
        return Ok(());
    }
    let now = Utc::now();
    user.display_name = display_name.to_string();
    user.updated_at = now;
    user.updated_by = *user_id;
    repositories.users().save(&user, user_id, &now).await?;
    Ok(())
}

/// 既定の②の署名の鍵の状態
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningStatus {
    /// 鍵を作っていれば、②の指紋
    pub fingerprint: Option<String>,
}

/// 署名の鍵を作った直後にだけ見せるもの
#[derive(Debug, Clone)]
pub struct SigningSetup {
    pub fingerprint: String,
    /// 復旧鍵。端末には残らないので、利用者が書き留める
    pub recovery_code: String,
}

/// 登録に端末鍵の公開鍵を記録する
async fn set_registration_public_key<R>(
    repositories: &R,
    registration: &AccountUser,
    public_key: &str,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let mut account = initialization_service::load_current_account(repositories)
        .await?
        .ok_or_else(|| ServiceError::NotFound("No current account".to_string()))?;
    let now = Utc::now();
    for entry in account.users.iter_mut() {
        if entry.device_id == registration.device_id {
            entry.public_key = Some(public_key.to_string());
            entry.updated_at = now;
        }
    }
    account.updated_at = now;
    repositories
        .accounts()
        .save(&account, &registration.user_id, &now)
        .await?;
    Ok(())
}

/// 現在の①の既定の②と、その登録
pub(crate) async fn primary_registration<R>(
    repositories: &R,
) -> Result<(AccountUser, User), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let account = initialization_service::load_current_account(repositories)
        .await?
        .ok_or_else(|| ServiceError::NotFound("No current account".to_string()))?;
    let registration = account
        .primary_user()
        .cloned()
        .ok_or_else(|| ServiceError::NotFound("No registered user".to_string()))?;
    let user = repositories
        .users()
        .find_by_id(&registration.user_id)
        .await?
        .ok_or_else(|| ServiceError::NotFound("User not found".to_string()))?;
    Ok((registration, user))
}

/// 既定の②の署名の鍵の状態
pub async fn signing_status<R>(repositories: &R) -> Result<SigningStatus, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, user) = primary_registration(repositories).await?;
    Ok(SigningStatus {
        fingerprint: user
            .signing_root
            .as_deref()
            .and_then(|root| repositories.fingerprint(root)),
    })
}

/// 既定の②の署名の鍵（復旧鍵とこの端末の鍵）を作り、署名を始める
///
/// すでに鍵を持つ②には作らない（作り直すと、他の端末や共有相手が覚えている指紋と合わなくなる）。
pub async fn set_up_signing<R, S>(repositories: &R, store: &S) -> Result<SigningSetup, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (registration, mut user) = primary_registration(repositories).await?;
    if user.signing_root.is_some() {
        return Err(ServiceError::ValidationError(
            "This user already has signing keys".to_string(),
        ));
    }
    let identity =
        repositories.create_signing_identity(&user.id, &registration.device_id, store)?;
    let now = Utc::now();
    user.signing_root = Some(identity.root.clone());
    user.signing_keys = identity.entries.clone();
    user.updated_at = now;
    user.updated_by = user.id;
    repositories.users().save(&user, &user.id, &now).await?;
    set_registration_public_key(repositories, &registration, &identity.device_public_key).await?;
    repositories.activate_device_key(&registration.device_id, store)?;
    Ok(SigningSetup {
        fingerprint: identity.fingerprint,
        recovery_code: identity.recovery_code,
    })
}

/// 既定の②が鍵を持ち、この端末の鍵が資格情報ストアにあれば、変更への署名を始める
pub async fn activate_signing<R, S>(repositories: &R, store: &S) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (registration, user) = primary_registration(repositories).await?;
    if user.signing_root.is_none() {
        return Ok(false);
    }
    Ok(repositories.activate_device_key(&registration.device_id, store)?)
}
