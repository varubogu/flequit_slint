//! 同期サーバでのプロジェクトの共有の口
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`「プロジェクトの共有」

use async_trait::async_trait;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use uuid::Uuid;

use super::folder_sync::MemberRequest;
use super::server_sync::{ServerConnection, ServerIdentity, ServerSyncError};
use super::signing::SecretStore;

/// 招待コードの中身
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInvite {
    pub url: String,
    /// サーバの中の置き場
    pub space_id: Uuid,
    pub project_id: ProjectId,
    pub owner_id: UserId,
    /// 所有者の起点（鍵 ID、16 進）
    pub owner_root: String,
}

/// 参加を頼んだプロジェクト
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskedProject {
    pub project_id: ProjectId,
    /// まだ所有者の承認を待っている
    pub is_waiting: bool,
}

#[async_trait]
pub trait ServerSharingPort: Send + Sync {
    /// 参加を頼む。サーバの言う所有者が招待コードと違えば、頼むのをやめて失敗する
    async fn ask_to_join<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        invite: &ServerInvite,
        display_name: &str,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// 参加の依頼を取り下げる
    async fn withdraw_join<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        project_id: &ProjectId,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// `user` が参加を頼んだプロジェクト。取り下げたもの、退出したもの、外されたものは除く
    async fn asked_projects(&self, user: &UserId) -> Result<Vec<AskedProject>, RepositoryError>;

    /// プロジェクトの置き場（最後の同期の時点）
    fn server_space(
        &self,
        connection: &ServerConnection,
        project_id: &ProjectId,
    ) -> Result<Option<Uuid>, RepositoryError>;

    /// 所有しているすべての置き場の、参加の依頼
    async fn server_member_requests<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<Vec<MemberRequest>, ServerSyncError>;

    async fn remove_server_member_request<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        request: &MemberRequest,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// 依頼した人のプロフィールを、依頼の起点で確かめて取り込む。まだ見えなければ `false`
    async fn adopt_member_profile<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        request: &MemberRequest,
        store: &S,
    ) -> Result<bool, ServerSyncError>;
}
