//! リポジトリと通信が共有する、メモリの上の状態

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::Utc;
use flequit_core::ports::folder_sync::FolderSyncReport;
use flequit_core::ports::server_sync::ServerSyncReport;
use flequit_model::models::accounts::account::Account;
use flequit_model::models::accounts::account_user::{AccountUser, AuthMethod, ServerLink};
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{AccountId, DeviceId, ProjectId, TagId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_types::errors::repository_error::RepositoryError;
use flequit_web_api::{
    AskedProject, Contents, Document, DocumentId, DocumentVersion, Documents, Edits,
    PreferencesEdit, ProjectEdit, WriteRequest, Written,
};
use tokio::sync::{Notify, watch};
use uuid::Uuid;

use crate::WebIdentity;
use crate::memory::ProjectData;
use crate::outbox::Outbox;
use crate::transport::TransportError;

/// 画面に出す、サーバとのつながりの様子
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// つながっていない間は読むだけで、変更は断られる
    pub is_online: bool,
    /// サーバに届いていない変更がある。いま閉じると失われる
    pub has_unsent: bool,
}

#[derive(Debug)]
pub(crate) struct State {
    pub identity: WebIdentity,
    pub account: Account,
    pub projects: BTreeMap<ProjectId, ProjectData>,
    pub users: BTreeMap<UserId, User>,
    pub bookmarks: BTreeMap<(ProjectId, TagId), TagBookmark>,
    /// 参加を頼んだ人の起点。承認するときにサーバへ送る
    pub roots: HashMap<UserId, String>,
    /// 参加を頼んだプロジェクト
    asked: Vec<AskedProject>,
    /// 自分が所有するプロジェクトの、サーバでの置き場
    spaces: HashMap<ProjectId, Uuid>,
    outbox: Outbox,
    /// 手元の中身の元になった版。まだサーバに無いプロジェクトは空の版
    versions: HashMap<DocumentId, DocumentVersion>,
    /// 断られた変更が手元に残っている。取り直すまで、続きの変更を受けない
    stale: HashSet<DocumentId>,
    /// 受け取った中身を、送っていない変更があったので使わなかった
    is_behind: bool,
    is_online: bool,
    /// 前に [`Self::take_report`] を呼んだ後に変わったもの
    rebuilt: BTreeSet<ProjectId>,
    is_user_rebuilt: bool,
    refused: Option<String>,
    is_full: bool,
    sent: usize,
    received: usize,
}

fn account_of(identity: &WebIdentity) -> Account {
    let now = Utc::now();
    let mut registration = AccountUser::local(identity.user_id, 0, now);
    registration.auth_method = AuthMethod::Server;
    registration.location = Some(identity.server_url.clone());
    registration.email = Some(identity.email.clone());
    registration.servers = vec![ServerLink {
        url: identity.server_url.clone(),
        device_id: DeviceId::new(),
        provider: None,
        email: Some(identity.email.clone()),
        created_at: now,
    }];
    Account {
        id: AccountId::new(),
        user_id: identity.user_id,
        email: Some(identity.email.clone()),
        display_name: None,
        avatar_url: None,
        provider: "server".into(),
        provider_id: None,
        is_active: true,
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: identity.user_id,
        users: vec![registration],
    }
}

pub(crate) fn invalid(message: &str) -> RepositoryError {
    RepositoryError::InvalidOperation(message.into())
}

impl State {
    pub fn new(identity: WebIdentity) -> Self {
        Self {
            account: account_of(&identity),
            identity,
            projects: BTreeMap::new(),
            users: BTreeMap::new(),
            bookmarks: BTreeMap::new(),
            roots: HashMap::new(),
            asked: Vec::new(),
            spaces: HashMap::new(),
            outbox: Outbox::default(),
            versions: HashMap::new(),
            stale: HashSet::new(),
            is_behind: false,
            is_online: true,
            rebuilt: BTreeSet::new(),
            is_user_rebuilt: false,
            refused: None,
            is_full: false,
            sent: 0,
            received: 0,
        }
    }

    fn preferences(&self) -> DocumentId {
        DocumentId::Preferences(self.identity.user_id)
    }

    fn status(&self) -> Status {
        Status {
            is_online: self.is_online,
            has_unsent: !self.outbox.is_empty(),
        }
    }

    /// ゴミ箱に無いプロジェクト
    pub fn project(&self, id: &ProjectId) -> Option<&ProjectData> {
        self.projects.get(id).filter(|data| !data.project.deleted)
    }

    /// 参加を頼んだプロジェクト。参加した後で見せてもらえなくなったものは除く
    pub fn asked(&self) -> Vec<AskedProject> {
        let shown = self.asked.iter().filter_map(|asked| {
            let is_here = self.projects.contains_key(&asked.project_id);
            (is_here || asked.is_waiting).then(|| AskedProject {
                is_waiting: !is_here,
                ..asked.clone()
            })
        });
        shown.collect()
    }

    pub fn space_of(&self, id: &ProjectId) -> Option<Uuid> {
        self.spaces.get(id).copied()
    }

    pub fn is_unsent(&self, id: DocumentId) -> bool {
        self.outbox.touches(id, self.preferences())
    }

    /// `id` を今変えてよいか
    fn check(&self, id: DocumentId) -> Result<(), RepositoryError> {
        if !self.is_online {
            return Err(RepositoryError::ServerUnreachable(
                "changes cannot be made without the server".into(),
            ));
        }
        if self.stale.contains(&id) {
            return Err(invalid("this is being read again from the server"));
        }
        match id {
            DocumentId::Project(project) => {
                let me = self.identity.user_id;
                match self.projects.get(&project).map(|data| data.role_of(me)) {
                    None => Err(RepositoryError::NotFound(format!("Project: {project}"))),
                    Some(Some(MemberRole::Owner | MemberRole::Editor)) => Ok(()),
                    Some(_) => Err(invalid("you may only read this project")),
                }
            }
            DocumentId::Profile(_) | DocumentId::Preferences(_) => {
                match self.versions.contains_key(&id) {
                    true => Ok(()),
                    false => Err(invalid("this is not on the server yet")),
                }
            }
        }
    }

    fn check_all(&self, edits: &[Edits]) -> Result<(), RepositoryError> {
        for edits in edits {
            let id = match edits {
                Edits::Project { project_id, .. } => DocumentId::Project(*project_id),
                Edits::Profile { user } => DocumentId::Profile(user.id),
                Edits::Preferences { .. } => self.preferences(),
            };
            self.check(id)?;
        }
        Ok(())
    }

    /// 手元に書き、送るものに足す。1 つでも書けなければ、何も変えない
    pub fn write(&mut self, all: Vec<Edits>) -> Result<(), RepositoryError> {
        self.check_all(&all)?;
        let (me, now) = (self.identity.user_id, Utc::now());
        let preferences = self.preferences();
        for edits in all {
            match &edits {
                Edits::Project { edits, .. } if edits.is_empty() => continue,
                Edits::Preferences { edits } if edits.is_empty() => continue,
                Edits::Project { project_id, edits } => {
                    if let Some(data) = self.projects.get_mut(project_id) {
                        for edit in edits {
                            data.apply(edit, me, now);
                        }
                    }
                }
                Edits::Profile { user } => {
                    self.users.insert(user.id, (**user).clone());
                }
                Edits::Preferences { edits } => {
                    for edit in edits {
                        match edit {
                            PreferencesEdit::PutTagBookmark(one) => {
                                let key = (one.project_id, one.tag_id);
                                self.bookmarks.insert(key, (**one).clone());
                            }
                            PreferencesEdit::RemoveTagBookmark { project_id, tag_id } => {
                                self.bookmarks.remove(&(*project_id, *tag_id));
                            }
                        }
                    }
                }
            }
            self.outbox.add(edits, preferences);
        }
        Ok(())
    }

    pub fn write_project(
        &mut self,
        project_id: ProjectId,
        edits: Vec<ProjectEdit>,
    ) -> Result<(), RepositoryError> {
        self.write(vec![Edits::Project { project_id, edits }])
    }

    /// 自分の所有する、新しいプロジェクトを作る
    pub fn create_project(&mut self, data: ProjectData) -> Result<(), RepositoryError> {
        let id = data.project.id;
        let put = ProjectEdit::PutProject(Box::new(data.project.clone()));
        self.projects.insert(id, data);
        let made = self.write_project(id, vec![put]);
        match made {
            Ok(()) => {
                let version = DocumentVersion::default();
                self.versions.insert(DocumentId::Project(id), version);
            }
            Err(_) => {
                self.projects.remove(&id);
            }
        }
        made
    }

    // --- 通信の側 ---

    pub fn close_operation(&mut self) {
        self.outbox.close();
    }

    pub fn next_request(&mut self) -> Option<Arc<WriteRequest>> {
        let versions = &self.versions;
        self.outbox
            .next(|id| versions.get(id).cloned().unwrap_or_default())
    }

    /// 要求が書かれた。続きの変更は、書いた後の版から始まる
    pub fn note_written(&mut self, request: &WriteRequest, written: Written) {
        self.outbox.settle();
        self.sent += request.writes.len();
        for (write, version) in request.writes.iter().zip(written.versions) {
            let id = match &write.edits {
                Edits::Project { project_id, .. } => DocumentId::Project(*project_id),
                Edits::Profile { user } => DocumentId::Profile(user.id),
                Edits::Preferences { .. } => self.preferences(),
            };
            self.versions.insert(id, version);
            // 作ったプロジェクトの置き場は、一覧で分かる
            self.is_behind |= write.base == DocumentVersion::default();
        }
    }

    /// 要求が断られた。元になった文書を取り直すまで、手元の中身は正しくない
    pub fn note_refused(&mut self, why: &TransportError) {
        let lost = self.outbox.refuse(self.preferences());
        self.stale.extend(lost);
        self.is_full |= *why == TransportError::Full;
        self.refused.get_or_insert_with(|| why.to_string());
    }

    pub fn set_online(&mut self, is_online: bool) {
        self.is_online = is_online;
    }

    /// まだ受け取っていないものがある
    pub fn note_behind(&mut self) {
        self.is_behind = true;
    }

    /// 取り直さなければならないものがある
    pub fn is_outdated(&self) -> bool {
        self.is_behind || !self.stale.is_empty()
    }

    /// `list` のうち、取り直すもの
    pub fn wanted(&mut self, list: &Documents) -> Vec<DocumentId> {
        self.is_behind = false;
        self.spaces = list
            .documents
            .iter()
            .filter_map(|shown| match shown.document {
                DocumentId::Project(id) => Some((id, shown.space_id?)),
                _ => None,
            })
            .collect();
        let changed = list.documents.iter().filter(|shown| {
            self.stale.contains(&shown.document)
                || self.versions.get(&shown.document) != Some(&shown.version)
        });
        changed.map(|shown| shown.document).collect()
    }

    /// 受け取った文書に入れ替える。送っていない変更があれば、それを送った後に取り直す
    pub fn receive(&mut self, id: DocumentId, document: Document) {
        if self.is_unsent(id) {
            self.is_behind = true;
            return;
        }
        match (id, document.contents) {
            (DocumentId::Project(id), Contents::Project(contents)) => {
                self.projects.insert(id, (*contents).into());
                self.rebuilt.insert(id);
            }
            (DocumentId::Profile(id), Contents::Profile(mut user)) => {
                if id == self.identity.user_id {
                    user.signing_root = Some(self.identity.root.clone());
                }
                self.users.insert(id, *user);
                self.is_user_rebuilt = true;
            }
            (DocumentId::Preferences(_), Contents::Preferences(contents)) => {
                self.bookmarks = contents
                    .tag_bookmarks
                    .into_iter()
                    .map(|one| ((one.project_id, one.tag_id), one))
                    .collect();
                self.asked = contents.asked;
                self.is_user_rebuilt = true;
            }
            _ => {
                tracing::warn!(?id, "the server answered with another document");
                return;
            }
        }
        self.received += 1;
        self.stale.remove(&id);
        self.versions.insert(id, document.version);
    }

    /// もう見せてもらえない文書を手元から消す
    pub fn forget_missing(&mut self, list: &Documents) {
        let shown: HashSet<DocumentId> = list.documents.iter().map(|one| one.document).collect();
        let gone: Vec<DocumentId> = self
            .versions
            .keys()
            .filter(|id| !shown.contains(id) && !self.is_unsent(**id))
            .copied()
            .collect();
        for id in gone {
            self.versions.remove(&id);
            self.stale.remove(&id);
            match id {
                DocumentId::Project(id) => {
                    self.projects.remove(&id);
                    self.rebuilt.insert(id);
                }
                DocumentId::Profile(id) => {
                    self.users.remove(&id);
                    self.is_user_rebuilt = true;
                }
                DocumentId::Preferences(_) => {
                    self.bookmarks.clear();
                    self.asked.clear();
                    self.is_user_rebuilt = true;
                }
            }
        }
    }

    /// 前に呼んだ後に変わったもの
    pub fn take_report(&mut self) -> ServerSyncReport {
        ServerSyncReport {
            received: FolderSyncReport {
                applied_changes: std::mem::take(&mut self.received),
                rebuilt_projects: std::mem::take(&mut self.rebuilt).into_iter().collect(),
                user_rebuilt: std::mem::take(&mut self.is_user_rebuilt),
                ..FolderSyncReport::default()
            },
            sent_items: std::mem::take(&mut self.sent),
            refused: self.refused.take(),
            is_full: std::mem::take(&mut self.is_full),
            is_waiting_for_keys: false,
        }
    }

    pub fn has_news(&self) -> bool {
        !self.rebuilt.is_empty() || self.is_user_rebuilt || self.refused.is_some()
    }
}

/// リポジトリと [`crate::Link`] が分け合うもの
#[derive(Debug)]
pub(crate) struct Shared {
    state: Mutex<State>,
    status: watch::Sender<Status>,
    /// 変更が足された
    pub edited: Notify,
    /// 送れる変更がある
    pub ready: Notify,
    /// 画面が読み直すものがある
    pub news: Notify,
}

impl Shared {
    pub fn new(identity: WebIdentity) -> Self {
        let state = State::new(identity);
        Self {
            status: watch::Sender::new(state.status()),
            state: Mutex::new(state),
            edited: Notify::new(),
            ready: Notify::new(),
            news: Notify::new(),
        }
    }

    /// 状態を読むか変える。`act` の中では待たない
    pub fn with<T>(&self, act: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.lock();
        let result = act(&mut state);
        let status = state.status();
        // 続けて変わっても、画面に届く順が入れ替わらないよう、ロックの中で知らせる
        self.status.send_if_modified(|shown| {
            let is_new = *shown != status;
            *shown = status;
            is_new
        });
        result
    }

    /// 変更する。書けたら、送る側を起こす
    pub fn write<T>(
        &self,
        act: impl FnOnce(&mut State) -> Result<T, RepositoryError>,
    ) -> Result<T, RepositoryError> {
        let result = self.with(act);
        if result.is_ok() {
            self.edited.notify_one();
        }
        result
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
