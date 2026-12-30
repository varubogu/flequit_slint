//! 同期サーバによる同期の口
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`

use std::collections::HashSet;

use async_trait::async_trait;
use flequit_model::types::id_types::{DeviceId, ProjectId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use flequit_types::errors::service_error::ServiceError;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::folder_sync::FolderSyncReport;
use super::signing::SecretStore;

/// サーバでの処理の失敗。画面は種類ごとに次にすることを示す
#[derive(Debug, Error)]
pub enum ServerSyncError {
    /// 入力した URL が使えない
    #[error("the server address is not usable: {0}")]
    BadAddress(String),
    /// つながらない。後でやり直す
    #[error("cannot reach the server: {0}")]
    Unreachable(String),
    /// ログインし直す
    #[error("the login is no longer valid")]
    LoginRequired,
    /// この端末がまだ承認されていない
    #[error("this device is not approved")]
    NotApproved,
    /// サーバのアカウントに、この端末に登録済みの別の②が結び付いている
    #[error("the account on the server belongs to another user of this device")]
    OtherUser,
    /// サーバの方式（中身を読めるか）が、ログインしたときに見せたものと違う
    #[error("the server keeps content in another way than at the login")]
    ContentChanged,
    /// サーバに無いか、見せてもらえない
    #[error("the server does not have it: {0}")]
    NotThere(String),
    /// 別の端末が先に書き換えていた。受け取り直してからやり直す
    #[error("another device changed it first")]
    Outdated,
    /// 招待コードが読めないか、サーバの所有者がコードのものと違う
    #[error("the invite code does not work")]
    InviteUnusable,
    /// 招待コードが、登録していないサーバのもの
    #[error("the invite is for another server: {0}")]
    OtherServer(String),
    /// 置き場の持ち主が、サーバの保存量の上限に達している
    #[error("the owner has used up the storage on the server")]
    Full,
    /// サーバが断ったか、思わぬ応答をした
    #[error("the server refused: {0}")]
    Refused(String),
    #[error(transparent)]
    Local(#[from] ServiceError),
}

impl From<RepositoryError> for ServerSyncError {
    fn from(error: RepositoryError) -> Self {
        Self::Local(error.into())
    }
}

/// サーバとの 1 つのつながり
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConnection {
    pub url: String,
    /// このサーバへ名乗る端末の ID。リフレッシュトークンもこの名前で置く
    pub device_id: DeviceId,
}

/// ログインしたアカウントの様子
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAccount {
    /// 結び付いている②と、その指紋の起点（16 進）
    pub user: Option<(UserId, String)>,
    pub is_approved: bool,
    pub email: String,
}

/// 別の端末の②として参加し、承認を待っている状態。承認されるまで①には登録しない
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingJoin {
    pub url: String,
    /// サーバへ名乗る端末の ID
    pub device_id: DeviceId,
    /// ②の登録の端末 ID。端末鍵はこの名前で置く
    pub key_device_id: DeviceId,
    pub user_id: UserId,
    pub root: String,
    pub public_key: String,
    pub email: String,
}

/// サーバに届いている、端末の承認の依頼
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerDeviceRequest {
    pub id: String,
    pub public_key: String,
    /// その端末の受け取り鍵を公開する、鍵の一覧の項目
    pub receive_key: String,
    pub device_name: String,
}

/// だれとして、どのサーバと同期するか
#[derive(Debug, Clone)]
pub struct ServerIdentity {
    pub connection: ServerConnection,
    /// ②の登録の端末 ID。端末鍵と受け取り鍵はこの名前で置く
    pub key_device_id: DeviceId,
    pub user_id: UserId,
    /// 指紋の起点（16 進）
    pub root: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerSyncReport {
    pub received: FolderSyncReport,
    pub sent_items: usize,
    /// サーバが預からなかった荷があれば、最初の理由
    pub refused: Option<String>,
    /// 預からなかった荷に、保存量の上限によるものがある
    pub is_full: bool,
    /// 中身を開ける鍵が、まだこの端末に届いていない置き場がある
    pub is_waiting_for_keys: bool,
}

/// サーバの運営者に中身が読めるか
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServerPrivacy {
    /// 運営者には読めないか。まだ知らなければ `None`
    pub hides_content: Option<bool>,
    /// 読めない方式か、それに変わるところ
    pub is_about_to_hide: bool,
    /// 読める方式に変えようとしていて、利用者の同意を待っている
    pub asks_to_read: bool,
}

/// ブラウザでのログインの途中
pub trait ServerLogin: Send {
    /// ブラウザで開く URL
    fn page(&self) -> &str;

    /// サーバの運営者には中身が読めないか
    fn hides_content(&self) -> bool;

    /// OS がアプリへ渡した、戻り先へのアドレスを受け取る。このログインへの応答でなければ `false`
    fn accept(&mut self, address: &str) -> bool;
}

/// サーバから届く、更新の合図
pub trait ServerNotices: Send {
    /// 次の合図を待つ。つながりが終わったら `false`。途中でやめても、届いた合図は失わない
    fn changed(&mut self) -> impl Future<Output = bool> + Send;
}

#[async_trait]
pub trait ServerSyncPort: Send + Sync {
    type Login: ServerLogin;
    type Notices: ServerNotices;

    /// ログインを始める。`url` は利用者の入力で、整えたものを [`Self::finish_login`] が返す
    ///
    /// `redirect` は、OS がアプリへ渡せる戻り先。無ければ、この端末の中で待ち受ける。
    async fn begin_login(
        &self,
        url: &str,
        device_id: &DeviceId,
        device_name: &str,
        redirect: Option<&str>,
    ) -> Result<Self::Login, ServerSyncError>;

    /// ブラウザから戻るのを待ち、トークンを `store` に置く。`redirect` を渡したなら、
    /// [`ServerLogin::accept`] が `true` を返した後に呼ぶ
    async fn finish_login<S: SecretStore>(
        &self,
        login: Self::Login,
        store: &S,
    ) -> Result<(ServerConnection, ServerAccount), ServerSyncError>;

    /// トークンと、サーバについて覚えたことを消す。サーバに届かなくても端末の側は必ず消す
    async fn sign_out<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    async fn server_account<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<ServerAccount, ServerSyncError>;

    /// サーバの運営者に中身が読めるか（最後の同期の時点）
    fn server_privacy(
        &self,
        connection: &ServerConnection,
    ) -> Result<ServerPrivacy, RepositoryError>;

    /// 運営者が中身を読める方式に変わることに同意する。自分の置き場の準備は、次の同期で行う
    fn let_server_read(&self, connection: &ServerConnection) -> Result<(), RepositoryError>;

    /// 端末鍵を持つことを示して、アカウントと端末に②を結び付ける
    async fn link_user<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        entries: &[String],
        store: &S,
    ) -> Result<ServerAccount, ServerSyncError>;

    /// この端末の承認を頼む。受け取り鍵も一緒に見せる
    async fn request_approval<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    async fn device_requests<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Vec<ServerDeviceRequest>, ServerSyncError>;

    async fn remove_server_device_request<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// サーバにある鍵の一覧の項目のうち、起点から確かめられたもの
    async fn server_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<Vec<String>, ServerSyncError>;

    async fn add_server_keys<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        entries: &[String],
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// 自分のほかの端末に、自分が読める置き場の鍵を配る
    async fn share_server_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// 復旧鍵で置き場の鍵を開け、自分の端末に配る
    async fn recover_server_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        recovery_code: &str,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// 参加する②のプロフィールを受け取る。サーバにまだ無ければ `false`
    async fn adopt_server_profile<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<bool, ServerSyncError>;

    /// 受け取って、確かめて、取り込み、手元の変更を送る。`skip` のプロジェクトには触れない
    async fn sync_server<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        skip: &HashSet<ProjectId>,
        store: &S,
    ) -> Result<ServerSyncReport, ServerSyncError>;

    /// 更新の合図を受け取り始める。合図が実際に届くと分かってから返る
    async fn server_notices<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Self::Notices, ServerSyncError>;

    /// プロジェクトをサーバへ載せる。中身は次の同期で送る
    async fn add_server_project<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        project_id: &ProjectId,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// プロジェクトをサーバから消す。手元には残る
    async fn remove_server_project<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        project_id: &ProjectId,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// サーバに載っているプロジェクト（最後の同期の時点）
    fn server_projects(
        &self,
        connection: &ServerConnection,
    ) -> Result<HashSet<ProjectId>, RepositoryError>;

    /// サーバに載っていて、送っていない変更のあるプロジェクト。通信はしない
    async fn unsent_server_projects(
        &self,
        connection: &ServerConnection,
    ) -> Result<HashSet<ProjectId>, RepositoryError>;

    fn pending_join(&self) -> Result<Option<PendingJoin>, RepositoryError>;

    fn set_pending_join(&self, pending: Option<&PendingJoin>) -> Result<(), RepositoryError>;
}
