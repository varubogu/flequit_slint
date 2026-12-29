//! ブラウザには無いもの: 署名の鍵、同期フォルダ、予定表の配信の設定
//!
//! 変更への署名は、サーバが委ねられた鍵で行う。

use std::collections::HashSet;
use std::path::Path;

use async_trait::async_trait;
use flequit_core::ports::folder_sync::{
    FolderSyncPort, FolderSyncReport, FolderSyncRequest, FolderUser, MemberRequest, PendingDevice,
    ProjectMember, QuarantinedItem,
};
use flequit_core::ports::server_calendar::{
    ServerCalendar, ServerCalendarPort, ServerCalendarSettings,
};
use flequit_core::ports::server_sync::{ServerConnection, ServerSyncError};
use flequit_core::ports::signing::{DeviceKey, NewSigningIdentity, SecretStore, SigningPort};
use flequit_core::services::project_sharing_service;
use flequit_model::types::id_types::{DeviceId, ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_types::errors::repository_error::RepositoryError;
use flequit_web_api::ProjectEdit;

use super::sync::only_in_the_app;
use super::{Result, WebRepositories};
use crate::link::Command;
use crate::state::invalid;

fn no_keys() -> RepositoryError {
    RepositoryError::ConfigurationError("a browser has no signing keys".into())
}

fn no_folder() -> RepositoryError {
    RepositoryError::ConfigurationError("a browser has no sync folder".into())
}

impl SigningPort for WebRepositories {
    fn create_signing_identity<S: SecretStore>(
        &self,
        _user_id: &UserId,
        _device_id: &DeviceId,
        _store: &S,
    ) -> Result<NewSigningIdentity> {
        Err(no_keys())
    }

    fn activate_device_key<S: SecretStore>(
        &self,
        _device_id: &DeviceId,
        _store: &S,
    ) -> Result<bool> {
        Ok(false)
    }

    fn fingerprint(&self, root: &str) -> Option<String> {
        let is_root = root.len() == 64 && root.bytes().all(|byte| byte.is_ascii_hexdigit());
        is_root.then(|| project_sharing_service::fingerprint(root))
    }

    fn create_device_key<S: SecretStore>(
        &self,
        _device_id: &DeviceId,
        _store: &S,
    ) -> Result<String> {
        Err(no_keys())
    }

    fn approve_device_key(&self, _user_id: &UserId, _public_key: &str) -> Result<String> {
        Err(no_keys())
    }

    fn approve_server_key(&self, _user_id: &UserId, _public_key: &str) -> Result<String> {
        Err(no_keys())
    }

    fn approve_with_recovery(
        &self,
        _user_id: &UserId,
        _root: &str,
        _recovery_code: &str,
        _public_key: &str,
    ) -> Result<String> {
        Err(no_keys())
    }

    fn receive_key_entry<S: SecretStore>(
        &self,
        _user_id: &UserId,
        _device_id: &DeviceId,
        _store: &S,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    fn recovery_receive_key_entry(
        &self,
        _user_id: &UserId,
        _root: &str,
        _recovery_code: &str,
    ) -> Result<String> {
        Err(no_keys())
    }

    fn is_receive_key_of(&self, _user_id: &UserId, _public_key: &str, _entry: &str) -> bool {
        false
    }

    fn has_recovery_receive_key(&self, _user_id: &UserId, _root: &str, _keys: &[String]) -> bool {
        false
    }

    fn revoke_device_key(&self, _user_id: &UserId, _key_id: &str) -> Result<String> {
        Err(no_keys())
    }

    fn describe_keys(&self, _user_id: &UserId, _root: &str, _keys: &[String]) -> Vec<DeviceKey> {
        Vec::new()
    }

    fn confirmation_code(&self, _root: &str, _public_key: &str) -> Option<String> {
        None
    }

    fn key_id_of(&self, _public_key: &str) -> Option<String> {
        None
    }
}

/// メンバーのほかは、同期フォルダのもの
#[async_trait]
impl FolderSyncPort for WebRepositories {
    async fn project_members(&self, project_id: &ProjectId) -> Result<Vec<ProjectMember>> {
        Ok(self.shared.with(|state| {
            let data = state.project(project_id);
            let members = data.into_iter().flat_map(|data| &data.members);
            members
                .map(|member| ProjectMember {
                    user_id: member.user_id,
                    role: member.role,
                    deleted: member.deleted,
                })
                .collect()
        }))
    }

    /// サーバが、アクセスの一覧にも同じ変更をする。自分を外すのは退出で、済むまで待つ
    async fn set_project_member(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        role: Option<MemberRole>,
        author: &UserId,
    ) -> Result<()> {
        let user_id = *user_id;
        let me = self.shared.with(|state| state.identity.user_id);
        if user_id == me && role.is_none() {
            let left = self.line.ask(|reply| Command::Leave(*project_id, reply));
            return left.await.map_err(|error| match error {
                ServerSyncError::Unreachable(why) => RepositoryError::ServerUnreachable(why),
                error => invalid(&error.to_string()),
            });
        }
        self.shared.write(|state| {
            let mine = state.project(project_id).and_then(|data| data.role_of(me));
            if mine != Some(MemberRole::Owner) || user_id == *author || user_id == me {
                return Err(invalid("a browser changes the members for the owner only"));
            }
            let edit = match role {
                Some(role) => ProjectEdit::PutMember {
                    user_id,
                    role,
                    root: state.roots.get(&user_id).cloned(),
                },
                None => ProjectEdit::RemoveMember { user_id },
            };
            state.write_project(*project_id, vec![edit])
        })
    }

    async fn sync_folder(&self, _request: &FolderSyncRequest) -> Result<FolderSyncReport> {
        Err(no_folder())
    }

    fn folder_users(&self, _folder: &Path, _me: &DeviceId) -> Result<Vec<FolderUser>> {
        Ok(Vec::new())
    }

    async fn adopt_folder_profile(
        &self,
        _folder: &Path,
        _me: &DeviceId,
        _user_id: &UserId,
        _expected_root: Option<&str>,
    ) -> Result<bool> {
        Err(no_folder())
    }

    fn write_member_request(&self, _folder: &Path, _request: &MemberRequest) -> Result<()> {
        Err(no_folder())
    }

    fn member_requests(
        &self,
        _folder: &Path,
        _project_id: &ProjectId,
    ) -> Result<Vec<MemberRequest>> {
        Ok(Vec::new())
    }

    fn remove_member_request(&self, _folder: &Path, _user_id: &UserId) -> Result<()> {
        Err(no_folder())
    }

    fn folder_has_project(
        &self,
        _folder: &Path,
        _me: &DeviceId,
        _project_id: &ProjectId,
    ) -> Result<bool> {
        Ok(false)
    }

    async fn unsent_projects(
        &self,
        _folder: &Path,
        _device_id: &DeviceId,
        _projects: &[ProjectId],
    ) -> Result<HashSet<ProjectId>> {
        Ok(HashSet::new())
    }

    fn write_device_request(
        &self,
        _folder: &Path,
        _user_id: &UserId,
        _device_id: &DeviceId,
        _public_key: &str,
        _device_name: &str,
    ) -> Result<()> {
        Err(no_folder())
    }

    fn pending_devices(
        &self,
        _folder: &Path,
        _user_id: &UserId,
        _root: &str,
        _entries: &[String],
    ) -> Result<Vec<PendingDevice>> {
        Ok(Vec::new())
    }

    fn remove_device_request(&self, _folder: &Path, _device_id: &DeviceId) -> Result<()> {
        Err(no_folder())
    }

    fn quarantined(&self) -> Result<Vec<QuarantinedItem>> {
        Ok(Vec::new())
    }

    fn discard_quarantined(&self) -> Result<()> {
        Ok(())
    }
}

type ServerResult<T> = std::result::Result<T, ServerSyncError>;

#[async_trait]
impl ServerCalendarPort for WebRepositories {
    async fn server_calendars<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _store: &S,
    ) -> ServerResult<Vec<ServerCalendar>> {
        only_in_the_app()
    }

    async fn create_server_calendar<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _settings: &ServerCalendarSettings,
        _store: &S,
    ) -> ServerResult<String> {
        only_in_the_app()
    }

    async fn change_server_calendar<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _id: &str,
        _settings: &ServerCalendarSettings,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    async fn rotate_server_calendar<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _id: &str,
        _store: &S,
    ) -> ServerResult<String> {
        only_in_the_app()
    }

    async fn delete_server_calendar<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _id: &str,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }
}
