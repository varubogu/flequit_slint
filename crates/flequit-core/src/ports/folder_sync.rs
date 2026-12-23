//! 同期フォルダによる同期の口
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use flequit_model::types::id_types::{DeviceId, ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_types::errors::repository_error::RepositoryError;

/// 1 回の同期で何を送り、何を受け取るか
#[derive(Debug, Clone)]
pub struct FolderSyncRequest {
    pub folder: PathBuf,
    /// この端末（同期フォルダの②の登録の `device_id`）
    pub device_id: DeviceId,
    /// 同期フォルダの②
    pub user_id: UserId,
    /// 書き出すプロジェクト
    pub send_projects: Vec<ProjectId>,
    /// 受け取らないプロジェクト（手動のプロジェクトを、手動の同期以外で）
    pub skip_projects: HashSet<ProjectId>,
    /// `Some` ならこのプロジェクトだけを受け取る（共有フォルダ）
    pub receive_only: Option<HashSet<ProjectId>>,
    /// 取り込む他の②のプロフィール（共有するプロジェクトのメンバー。鍵の一覧を知るため）
    pub member_profiles: Vec<UserId>,
    /// 自分の端末どうしの同期フォルダ。自分の個人設定（知っている起点を含む）を送受信し、
    /// 送るプロジェクトのメンバーのプロフィールも添える
    pub include_preferences: bool,
}

/// 1 回の同期の結果
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderSyncReport {
    pub sent_documents: usize,
    pub applied_changes: usize,
    /// 今回の取り込みの後も隔離に残っている変更
    pub quarantined_changes: usize,
    /// SQLite を作り直したプロジェクト（画面を読み直す）
    pub rebuilt_projects: Vec<ProjectId>,
    /// プロフィールか個人設定を作り直した
    pub user_rebuilt: bool,
    /// 作り直しの間に新しい書き込みが入り、次の同期に回した文書がある
    pub interrupted: bool,
}

/// 同期フォルダにある②（参加の候補）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderUser {
    pub user_id: UserId,
    pub display_name: String,
    pub fingerprint: String,
}

/// 承認待ちの端末
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDevice {
    pub device_id: DeviceId,
    pub device_name: String,
    pub public_key: String,
    pub confirmation_code: String,
}

/// プロジェクトへの参加の依頼（共有フォルダの `requests/members/{UserId}.json`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRequest {
    pub project_id: ProjectId,
    pub user_id: UserId,
    pub display_name: String,
    /// 依頼した②の起点（鍵 ID、16 進）
    pub root: String,
}

/// プロジェクトのメンバー（Automerge の文書から読んだもの）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMember {
    pub user_id: UserId,
    pub role: MemberRole,
    pub deleted: bool,
}

/// 隔離した変更
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantinedItem {
    pub document: String,
    pub hash: String,
    pub reason: String,
}

#[async_trait]
pub trait FolderSyncPort: Send + Sync {
    /// 送って、受け取って、確かめて、取り込み、SQLite を作り直す
    async fn sync_folder(
        &self,
        request: &FolderSyncRequest,
    ) -> Result<FolderSyncReport, RepositoryError>;

    /// 同期フォルダにある、鍵を持つ②
    fn folder_users(
        &self,
        folder: &Path,
        me: &DeviceId,
    ) -> Result<Vec<FolderUser>, RepositoryError>;

    /// 同期フォルダの②のプロフィールを取り込む。`expected_root` があれば、フォルダの起点がそれと
    /// 一致するときだけ取り込む。無ければフォルダで見た起点を信用する（初回の信用）
    async fn adopt_folder_profile(
        &self,
        folder: &Path,
        me: &DeviceId,
        user_id: &UserId,
        expected_root: Option<&str>,
    ) -> Result<bool, RepositoryError>;

    fn write_member_request(
        &self,
        folder: &Path,
        request: &MemberRequest,
    ) -> Result<(), RepositoryError>;

    /// `project_id` への参加の依頼
    fn member_requests(
        &self,
        folder: &Path,
        project_id: &ProjectId,
    ) -> Result<Vec<MemberRequest>, RepositoryError>;

    fn remove_member_request(&self, folder: &Path, user_id: &UserId)
    -> Result<(), RepositoryError>;

    /// プロジェクトのメンバー（Automerge の文書から）
    async fn project_members(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<ProjectMember>, RepositoryError>;

    /// メンバーを足す・役割を変える（`Some`）、外す（`None`）。この端末の鍵で署名した変更になる。
    /// `author` が所有者なら、手元で知っているメンバーの起点もプロジェクトへ書く
    async fn set_project_member(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        role: Option<MemberRole>,
        author: &UserId,
    ) -> Result<(), RepositoryError>;

    /// 他の端末が `folder` へ書き出した `project_id` があるか
    fn folder_has_project(
        &self,
        folder: &Path,
        me: &DeviceId,
        project_id: &ProjectId,
    ) -> Result<bool, RepositoryError>;

    /// 書き出した後に手元で変わった（または Automerge へ未反映の書き込みがある）プロジェクト
    async fn unsent_projects(
        &self,
        folder: &Path,
        device_id: &DeviceId,
        projects: &[ProjectId],
    ) -> Result<HashSet<ProjectId>, RepositoryError>;

    /// 端末の承認の依頼を書く
    fn write_device_request(
        &self,
        folder: &Path,
        user_id: &UserId,
        device_id: &DeviceId,
        public_key: &str,
        device_name: &str,
    ) -> Result<(), RepositoryError>;

    /// `user_id` への承認の依頼のうち、まだ鍵の一覧に無いもの
    fn pending_devices(
        &self,
        folder: &Path,
        user_id: &UserId,
        root: &str,
        entries: &[String],
    ) -> Result<Vec<PendingDevice>, RepositoryError>;

    fn remove_device_request(
        &self,
        folder: &Path,
        device_id: &DeviceId,
    ) -> Result<(), RepositoryError>;

    fn quarantined(&self) -> Result<Vec<QuarantinedItem>, RepositoryError>;

    fn discard_quarantined(&self) -> Result<(), RepositoryError>;
}
