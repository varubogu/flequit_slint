//! 同期フォルダによる同期と、端末の承認・失効
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`

use std::collections::HashSet;
use std::path::PathBuf;

use chrono::Utc;
use flequit_model::models::accounts::account::Account;
use flequit_model::models::accounts::account_user::{AccountUser, AuthMethod};
use flequit_model::models::task_projects::project::Project;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{DeviceId, ProjectId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_types::errors::service_error::ServiceError;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::folder_sync::{
    FolderSyncReport, FolderSyncRequest, FolderUser, PendingDevice, QuarantinedItem,
};
use crate::ports::signing::{DeviceKey, SecretStore};
use crate::services::account_service::primary_registration;
use crate::services::initialization_service;

/// 同期フォルダの状態（画面に出す）
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderSyncStatus {
    /// 既定の②の同期フォルダ
    pub folder: Option<String>,
    /// この端末の鍵が、まだ②の鍵の一覧で認められていない（承認待ち）
    pub awaiting_approval: bool,
    /// 承認待ちのとき、既存の端末で見比べる確認コード
    pub confirmation_code: Option<String>,
}

fn sync_folder_of(registration: &AccountUser) -> Option<PathBuf> {
    match registration.auth_method {
        AuthMethod::CloudStorage => registration.location.as_ref().map(PathBuf::from),
        _ => None,
    }
}

async fn require_folder<R>(repositories: &R) -> Result<(AccountUser, User, PathBuf), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (registration, user) = primary_registration(repositories).await?;
    let folder = sync_folder_of(&registration)
        .ok_or_else(|| ServiceError::ValidationError("No sync folder is set".to_string()))?;
    Ok((registration, user, folder))
}

/// 鍵の一覧の項目を②に足す
pub(crate) async fn save_user_entries<R>(
    repositories: &R,
    mut user: User,
    entries: Vec<String>,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let now = Utc::now();
    user.signing_keys.extend(entries);
    user.updated_at = now;
    user.updated_by = user.id;
    repositories.users().save(&user, &user.id, &now).await?;
    Ok(())
}

/// 既定の②の同期フォルダを決める（`None` で外す）
pub async fn set_sync_folder<R>(
    repositories: &R,
    folder: Option<PathBuf>,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let mut account = initialization_service::load_current_account(repositories)
        .await?
        .ok_or_else(|| ServiceError::NotFound("No current account".to_string()))?;
    let Some(primary) = account
        .primary_user()
        .map(|registration| registration.device_id)
    else {
        return Err(ServiceError::NotFound("No registered user".to_string()));
    };
    let now = Utc::now();
    for registration in account.users.iter_mut().filter(|r| r.device_id == primary) {
        match &folder {
            Some(path) => {
                registration.auth_method = AuthMethod::CloudStorage;
                registration.location = Some(path.to_string_lossy().into_owned());
            }
            None => {
                registration.auth_method = AuthMethod::Local;
                registration.location = None;
            }
        }
        registration.updated_at = now;
    }
    account.updated_at = now;
    let author = account
        .primary_user()
        .map(|r| r.user_id)
        .unwrap_or(account.user_id);
    repositories
        .accounts()
        .save(&account, &author, &now)
        .await?;
    Ok(())
}

/// 同期フォルダの状態
pub async fn status<R>(repositories: &R) -> Result<FolderSyncStatus, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (registration, user) = primary_registration(repositories).await?;
    let folder = sync_folder_of(&registration).map(|path| path.to_string_lossy().into_owned());
    let mut status = FolderSyncStatus {
        folder,
        ..Default::default()
    };
    if let (Some(root), Some(public_key)) = (&user.signing_root, &registration.public_key) {
        let mine = repositories.key_id_of(public_key);
        let approved = repositories
            .describe_keys(&user.id, root, &user.signing_keys)
            .iter()
            .any(|key| Some(&key.key_id) == mine.as_ref() && key.role == "device" && !key.revoked);
        if !approved {
            status.awaiting_approval = true;
            status.confirmation_code = repositories.confirmation_code(root, public_key);
        }
    }
    Ok(status)
}

/// 自分の端末どうしの同期フォルダで送るプロジェクト: `me` が所有するものと、共有で参加したもの。
/// 退出したプロジェクトも含む（退出したことを自分の他の端末へ伝えるため）
async fn synced_projects<R>(repositories: &R, me: &UserId) -> Result<Vec<Project>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let mut synced = Vec::new();
    for project in repositories.projects().find_all().await? {
        if project.owner_id == Some(*me)
            || repositories
                .project_members(&project.id)
                .await?
                .iter()
                .any(|member| member.user_id == *me)
        {
            synced.push(project);
        }
    }
    Ok(synced)
}

/// 鍵の一覧の起点を知っている、`me` 以外の②（招待・承認や、共有プロジェクトで知ったもの）
pub(crate) async fn known_people<R>(
    repositories: &R,
    me: &UserId,
) -> Result<Vec<UserId>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    Ok(repositories
        .users()
        .find_all()
        .await?
        .into_iter()
        .filter(|user| user.id != *me && user.signing_root.is_some())
        .map(|user| user.id)
        .collect())
}

/// 同期フォルダと同期する
///
/// `manual_projects` は「手動」にしたプロジェクト。`manual_run`（「今すぐ同期」）のときだけ送受信する。
pub async fn sync_now<R>(
    repositories: &R,
    manual_projects: &HashSet<ProjectId>,
    manual_run: bool,
) -> Result<FolderSyncReport, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (registration, user, folder) = require_folder(repositories).await?;
    let skip: HashSet<ProjectId> = if manual_run {
        HashSet::new()
    } else {
        manual_projects.clone()
    };
    let send_projects: Vec<ProjectId> = synced_projects(repositories, &user.id)
        .await?
        .into_iter()
        .map(|project| project.id)
        .filter(|id| !skip.contains(id))
        .collect();
    let member_profiles = known_people(repositories, &user.id).await?;
    let request = FolderSyncRequest {
        folder,
        device_id: registration.device_id,
        user_id: user.id,
        send_projects,
        skip_projects: skip,
        receive_only: None,
        member_profiles,
        include_preferences: true,
    };
    Ok(repositories.sync_folder(&request).await?)
}

/// 同期フォルダにある②（参加の候補）
pub async fn folder_users<R>(
    repositories: &R,
    folder: &std::path::Path,
) -> Result<Vec<FolderUser>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (registration, _) = primary_registration(repositories).await?;
    Ok(repositories.folder_users(folder, &registration.device_id)?)
}

/// この端末を、同期フォルダにある②として参加させる。戻り値は既存の端末で見比べる確認コード
pub async fn join_folder_user<R, S>(
    repositories: &R,
    store: &S,
    folder: PathBuf,
    user_id: &UserId,
    device_name: &str,
) -> Result<String, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let account = initialization_service::load_current_account(repositories)
        .await?
        .ok_or_else(|| ServiceError::NotFound("No current account".to_string()))?;
    if account
        .users
        .iter()
        .any(|registration| registration.user_id == *user_id)
    {
        return Err(ServiceError::ValidationError(
            "This user is already registered on this device".to_string(),
        ));
    }
    let device_id = DeviceId::new();
    if !repositories
        .adopt_folder_profile(&folder, &device_id, user_id, None)
        .await?
    {
        return Err(ServiceError::NotFound(
            "The user is not in the sync folder".to_string(),
        ));
    }
    let user = repositories
        .users()
        .find_by_id(user_id)
        .await?
        .ok_or_else(|| ServiceError::NotFound("User not found".to_string()))?;
    let root = user
        .signing_root
        .clone()
        .ok_or_else(|| ServiceError::ValidationError("The user has no signing keys".to_string()))?;

    let public_key = repositories.create_device_key(&device_id, store)?;
    let mut registration = AccountUser::local(*user_id, 0, Utc::now());
    registration.device_id = device_id;
    registration.auth_method = AuthMethod::CloudStorage;
    registration.location = Some(folder.to_string_lossy().into_owned());
    registration.email = user.email.clone();
    registration.public_key = Some(public_key.clone());
    register_as_default(repositories, account, registration).await?;

    repositories.write_device_request(&folder, user_id, &device_id, &public_key, device_name)?;
    repositories.activate_device_key(&device_id, store)?;
    repositories
        .confirmation_code(&root, &public_key)
        .ok_or_else(|| {
            ServiceError::InternalError("could not make a confirmation code".to_string())
        })
}

/// ②の登録を①に足し、既定の②にする
pub(crate) async fn register_as_default<R>(
    repositories: &R,
    mut account: Account,
    registration: AccountUser,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let now = Utc::now();
    let user_id = registration.user_id;
    for other in account.users.iter_mut() {
        other.order_index += 1;
    }
    account.users.push(registration);
    // 古い版のアプリのために、旧項目も既定の②を指す
    account.user_id = user_id;
    account.updated_at = now;
    repositories
        .accounts()
        .save(&account, &user_id, &now)
        .await?;
    Ok(())
}

/// 既定の②への、承認待ちの端末
pub async fn pending_devices<R>(repositories: &R) -> Result<Vec<PendingDevice>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, user, folder) = match require_folder(repositories).await {
        Ok(found) => found,
        Err(ServiceError::ValidationError(_)) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let Some(root) = &user.signing_root else {
        return Ok(Vec::new());
    };
    Ok(repositories.pending_devices(&folder, &user.id, root, &user.signing_keys)?)
}

/// 承認待ちの端末を承認する（この端末の鍵で署名した追加の項目を、②の鍵の一覧へ足す）
pub async fn approve_device<R>(repositories: &R, device_id: &DeviceId) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, user, folder) = require_folder(repositories).await?;
    let pending = pending_devices(repositories).await?;
    let device = pending
        .iter()
        .find(|device| device.device_id == *device_id)
        .ok_or_else(|| ServiceError::NotFound("No such approval request".to_string()))?;
    let entry = repositories.approve_device_key(&user.id, &device.public_key)?;
    save_user_entries(repositories, user, vec![entry]).await?;
    repositories.remove_device_request(&folder, device_id)?;
    Ok(())
}

/// 承認待ちの端末を断る（依頼を消す）
pub async fn reject_device<R>(repositories: &R, device_id: &DeviceId) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, _, folder) = require_folder(repositories).await?;
    repositories.remove_device_request(&folder, device_id)?;
    Ok(())
}

/// 承認できる端末が無いとき、復旧鍵でこの端末を承認する
pub async fn approve_with_recovery<R>(
    repositories: &R,
    recovery_code: &str,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (registration, user) = primary_registration(repositories).await?;
    let root = user
        .signing_root
        .clone()
        .ok_or_else(|| ServiceError::ValidationError("The user has no signing keys".to_string()))?;
    let public_key = registration
        .public_key
        .clone()
        .ok_or_else(|| ServiceError::ValidationError("This device has no key yet".to_string()))?;
    let entry = repositories.approve_with_recovery(&user.id, &root, recovery_code, &public_key)?;
    save_user_entries(repositories, user, vec![entry]).await?;
    if let Some(folder) = sync_folder_of(&registration) {
        repositories.remove_device_request(&folder, &registration.device_id)?;
    }
    Ok(())
}

/// 既定の②の鍵の一覧
pub async fn device_keys<R>(repositories: &R) -> Result<Vec<DeviceKey>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, user) = primary_registration(repositories).await?;
    let Some(root) = &user.signing_root else {
        return Ok(Vec::new());
    };
    Ok(repositories.describe_keys(&user.id, root, &user.signing_keys))
}

/// 既定の②の端末鍵を失効させる（この端末の鍵は失効できない）
pub async fn revoke_device<R>(repositories: &R, key_id: &str) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, user) = primary_registration(repositories).await?;
    let entry = repositories.revoke_device_key(&user.id, key_id)?;
    save_user_entries(repositories, user, vec![entry]).await
}

pub fn quarantined<R>(repositories: &R) -> Result<Vec<QuarantinedItem>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    Ok(repositories.quarantined()?)
}

pub fn discard_quarantined<R>(repositories: &R) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    Ok(repositories.discard_quarantined()?)
}

/// 同期フォルダで送るプロジェクト（既定の②が所有するものと、共有で参加したもの）の ID と名前
pub async fn folder_projects<R>(repositories: &R) -> Result<Vec<(ProjectId, String)>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, user) = primary_registration(repositories).await?;
    let mut projects: Vec<(ProjectId, String)> = synced_projects(repositories, &user.id)
        .await?
        .into_iter()
        .map(|project| (project.id, project.name))
        .collect();
    projects.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(projects)
}

/// 既定の②が所有するプロジェクトの ID と名前
pub async fn owned_projects<R>(repositories: &R) -> Result<Vec<(ProjectId, String)>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, user) = primary_registration(repositories).await?;
    let mut projects: Vec<(ProjectId, String)> = repositories
        .projects()
        .find_all()
        .await?
        .into_iter()
        .filter(|project| project.owner_id == Some(user.id))
        .map(|project| (project.id, project.name))
        .collect();
    projects.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(projects)
}

/// 書き出した後に手元で変わったプロジェクト（同期フォルダと共有フォルダ）
pub async fn unsent_projects<R>(
    repositories: &R,
    shared: &[crate::services::project_sharing_service::SharedFolder],
) -> Result<HashSet<ProjectId>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (registration, user) = primary_registration(repositories).await?;
    let mut unsent = HashSet::new();
    if let Some(folder) = sync_folder_of(&registration) {
        let synced: Vec<ProjectId> = synced_projects(repositories, &user.id)
            .await?
            .into_iter()
            .map(|project| project.id)
            .collect();
        unsent.extend(
            repositories
                .unsent_projects(&folder, &registration.device_id, &synced)
                .await?,
        );
    }
    for shared in shared {
        if repositories
            .projects()
            .find_by_id(&shared.project_id)
            .await?
            .is_none()
        {
            continue;
        }
        unsent.extend(
            repositories
                .unsent_projects(
                    &shared.folder,
                    &registration.device_id,
                    &[shared.project_id],
                )
                .await?,
        );
    }
    Ok(unsent)
}
