//! 同期サーバの口。画面は、アプリと同じ「サーバとの同期」の仕組みで動く
//!
//! 端末の鍵で行うこと（端末の承認、置き場の鍵の受け渡し、招待コード等）は、ブラウザではできない。

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;

use async_trait::async_trait;
use flequit_core::ports::folder_sync::MemberRequest;
use flequit_core::ports::server_sharing::{AskedProject, ServerInvite, ServerSharingPort};
use flequit_core::ports::server_sync::{
    PendingJoin, ServerAccount, ServerConnection, ServerDeviceRequest, ServerIdentity, ServerLogin,
    ServerPrivacy, ServerSyncError, ServerSyncPort, ServerSyncReport,
};
use flequit_core::ports::signing::SecretStore;
use flequit_model::types::id_types::{DeviceId, ProjectId, UserId};
use flequit_web_api::{DocumentId, JoinRequest};
use uuid::Uuid;

use super::{Result, WebRepositories};
use crate::link::{Command, WebNotices};

type ServerResult<T> = std::result::Result<T, ServerSyncError>;

/// アプリですること
pub(super) fn only_in_the_app<T>() -> ServerResult<T> {
    Err(ServerSyncError::Refused(
        "this is done in the app, not in a browser".into(),
    ))
}

/// ログインは、画面を始める前に済ませる
#[derive(Debug)]
pub struct NoLogin(Infallible);

impl ServerLogin for NoLogin {
    fn page(&self) -> &str {
        match self.0 {}
    }

    fn hides_content(&self) -> bool {
        match self.0 {}
    }
}

impl WebRepositories {
    fn account(&self) -> ServerAccount {
        self.shared.with(|state| ServerAccount {
            user: Some((state.identity.user_id, state.identity.root.clone())),
            is_approved: true,
            email: state.identity.email.clone(),
        })
    }

    /// 中身のある（もうサーバに送った）プロジェクト
    fn projects_where(&self, accept: impl Fn(bool) -> bool) -> HashSet<ProjectId> {
        self.shared.with(|state| {
            let ids = state.projects.keys().copied();
            ids.filter(|id| accept(state.is_unsent(DocumentId::Project(*id))))
                .collect()
        })
    }
}

#[async_trait]
impl ServerSyncPort for WebRepositories {
    type Login = NoLogin;
    type Notices = WebNotices;

    async fn begin_login(
        &self,
        _url: &str,
        _device_id: &DeviceId,
        _device_name: &str,
    ) -> ServerResult<NoLogin> {
        only_in_the_app()
    }

    async fn finish_login<S: SecretStore>(
        &self,
        login: NoLogin,
        _store: &S,
    ) -> ServerResult<(ServerConnection, ServerAccount)> {
        match login.0 {}
    }

    async fn sign_out<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    async fn server_account<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _store: &S,
    ) -> ServerResult<ServerAccount> {
        Ok(self.account())
    }

    fn server_privacy(&self, _connection: &ServerConnection) -> Result<ServerPrivacy> {
        Ok(ServerPrivacy {
            hides_content: Some(false),
            ..ServerPrivacy::default()
        })
    }

    fn let_server_read(&self, _connection: &ServerConnection) -> Result<()> {
        Ok(())
    }

    async fn link_user<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _entries: &[String],
        _store: &S,
    ) -> ServerResult<ServerAccount> {
        only_in_the_app()
    }

    async fn request_approval<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    async fn device_requests<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _store: &S,
    ) -> ServerResult<Vec<ServerDeviceRequest>> {
        Ok(Vec::new())
    }

    async fn remove_server_device_request<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _id: &str,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    /// 鍵の一覧はブラウザに見せない（`flequit_web_api::Contents::Profile`）
    async fn server_keys<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _store: &S,
    ) -> ServerResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn add_server_keys<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _entries: &[String],
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    async fn share_server_keys<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    async fn recover_server_keys<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _recovery_code: &str,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    async fn adopt_server_profile<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _store: &S,
    ) -> ServerResult<bool> {
        only_in_the_app()
    }

    /// 残りを送り、変わったものを取り直す。変更はすぐに送るので、「手動」のプロジェクトも分けない
    async fn sync_server<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _skip: &HashSet<ProjectId>,
        _store: &S,
    ) -> ServerResult<ServerSyncReport> {
        self.line.ask(Command::Sync).await
    }

    async fn server_notices<S: SecretStore>(
        &self,
        _connection: &ServerConnection,
        _store: &S,
    ) -> ServerResult<WebNotices> {
        self.line.listen().await
    }

    /// どのプロジェクトも、作ったときからサーバにある
    async fn add_server_project<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _project_id: &ProjectId,
        _store: &S,
    ) -> ServerResult<()> {
        Ok(())
    }

    /// 端末に残すものが無いので、消えてしまう
    async fn remove_server_project<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _project_id: &ProjectId,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    fn server_projects(&self, _connection: &ServerConnection) -> Result<HashSet<ProjectId>> {
        Ok(self.projects_where(|_| true))
    }

    async fn unsent_server_projects(
        &self,
        _connection: &ServerConnection,
    ) -> Result<HashSet<ProjectId>> {
        Ok(self.projects_where(|is_unsent| is_unsent))
    }

    fn pending_join(&self) -> Result<Option<PendingJoin>> {
        Ok(None)
    }

    fn set_pending_join(&self, _pending: Option<&PendingJoin>) -> Result<()> {
        Ok(())
    }
}

#[async_trait]
impl ServerSharingPort for WebRepositories {
    async fn ask_to_join<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _invite: &ServerInvite,
        _display_name: &str,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    async fn withdraw_join<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _project_id: &ProjectId,
        _store: &S,
    ) -> ServerResult<()> {
        only_in_the_app()
    }

    async fn asked_projects(&self, _user: &UserId) -> Result<Vec<AskedProject>> {
        Ok(Vec::new())
    }

    /// 招待コードはアプリで作る
    fn server_space(
        &self,
        _connection: &ServerConnection,
        _project_id: &ProjectId,
    ) -> Result<Option<Uuid>> {
        Ok(None)
    }

    async fn server_member_requests<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        _store: &S,
    ) -> ServerResult<Vec<MemberRequest>> {
        let requests = self.line.ask(Command::JoinRequests).await?;
        let requests = requests.into_iter().map(|request| MemberRequest {
            project_id: request.project_id,
            user_id: request.user_id,
            display_name: request.display_name,
            root: request.root,
        });
        Ok(requests.collect())
    }

    async fn remove_server_member_request<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        request: &MemberRequest,
        _store: &S,
    ) -> ServerResult<()> {
        let request = JoinRequest {
            project_id: request.project_id,
            user_id: request.user_id,
            root: request.root.clone(),
            display_name: request.display_name.clone(),
        };
        self.line
            .ask(|reply| Command::Decline(request, reply))
            .await
    }

    /// 起点を覚えて、承認するときに送る。プロフィールは、メンバーになった後に届く
    async fn adopt_member_profile<S: SecretStore>(
        &self,
        _identity: &ServerIdentity,
        request: &MemberRequest,
        _store: &S,
    ) -> ServerResult<bool> {
        self.shared.with(|state| {
            let roots: &mut HashMap<UserId, String> = &mut state.roots;
            roots.insert(request.user_id, request.root.clone());
        });
        Ok(true)
    }
}
