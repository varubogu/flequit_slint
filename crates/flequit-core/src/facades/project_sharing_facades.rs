//! プロジェクトの共有（ViewModel から呼ぶ）

use std::collections::HashSet;
use std::path::Path;

use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_types::errors::service_error::ServiceError;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::folder_sync::FolderSyncReport;
use crate::services::{folder_sync_service, project_sharing_service};

pub use crate::services::project_sharing_service::{
    MemberRequestView, MemberView, ProjectSummary, SharedFolder, fingerprint,
};

pub async fn share_project<R>(
    repositories: &R,
    project_id: &ProjectId,
    folder: &Path,
) -> Result<String, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::share_project(repositories, project_id, folder).await
}

pub async fn invite_code<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<String, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::invite_code(repositories, project_id).await
}

pub async fn join_with_invite<R>(
    repositories: &R,
    code: &str,
    folder: &Path,
) -> Result<(ProjectId, String), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::join_with_invite(repositories, code, folder).await
}

pub async fn sync_shared<R>(
    repositories: &R,
    shared: &SharedFolder,
) -> Result<FolderSyncReport, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::sync_shared(repositories, shared).await
}

pub async fn member_requests<R>(
    repositories: &R,
    shared: &SharedFolder,
) -> Result<Vec<MemberRequestView>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::member_requests(repositories, shared).await
}

pub async fn approve_member<R>(
    repositories: &R,
    shared: &SharedFolder,
    user_id: &UserId,
    role: MemberRole,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::approve_member(repositories, shared, user_id, role).await
}

pub fn reject_member<R>(
    repositories: &R,
    shared: &SharedFolder,
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::reject_member(repositories, shared, user_id)
}

pub async fn members<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<Vec<MemberView>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::members(repositories, project_id).await
}

pub async fn set_member_role<R>(
    repositories: &R,
    project_id: &ProjectId,
    user_id: &UserId,
    role: Option<MemberRole>,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::set_member_role(repositories, project_id, user_id, role).await
}

pub async fn leave_project<R>(repositories: &R, shared: &SharedFolder) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::leave_project(repositories, shared).await
}

pub async fn transfer_ownership<R>(
    repositories: &R,
    shared: &SharedFolder,
    new_owner: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::transfer_ownership(repositories, shared, new_owner).await
}

pub async fn unlinked_projects<R>(
    repositories: &R,
    linked: &[SharedFolder],
) -> Result<Vec<(ProjectId, String)>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::unlinked_projects(repositories, linked).await
}

pub async fn link_shared_folder<R>(
    repositories: &R,
    project_id: &ProjectId,
    folder: &Path,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::link_shared_folder(repositories, project_id, folder).await
}

pub async fn owned_projects<R>(repositories: &R) -> Result<Vec<(ProjectId, String)>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    folder_sync_service::owned_projects(repositories).await
}

pub async fn project_summary<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<Option<ProjectSummary>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    project_sharing_service::project_summary(repositories, project_id).await
}

/// 未送信のプロジェクト（サイドバーの印と、即時の送信に使う）
pub async fn unsent_projects<R>(
    repositories: &R,
    shared: &[SharedFolder],
) -> Result<HashSet<ProjectId>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    folder_sync_service::unsent_projects(repositories, shared).await
}
