//! 偽のサーバとのやりとりを通したテスト。本物のサーバとは `flequit-sync-tests` で確かめる

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::initialization_facades::load_all_project_trees;
use flequit_core::ports::folder_sync::FolderSyncPort;
use flequit_core::ports::infrastructure_repositories::{
    ProjectWrite, TagBookmarkRepositoryPort, TagRepositoryExt, TransactionalDeletionPort,
    TransactionalRestorePort, TransactionalWritePort,
};
use flequit_core::ports::server_sharing::{AskedProject as Asked, ServerInvite, ServerSharingPort};
use flequit_core::ports::server_sync::{
    ServerConnection, ServerIdentity, ServerNotices, ServerSyncError, ServerSyncPort,
    ServerSyncReport,
};
use flequit_core::ports::signing::SecretStore;
use flequit_core::ports::web_access::WebAccessPort;
use flequit_model::models::task_projects::member::Member;
use flequit_model::models::task_projects::project::Project;
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::Task;
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{
    DeviceId, MemberId, ProjectId, RecurrenceRuleId, TagBookmarkId, TagId, TaskId, TaskListId,
    UserId,
};
use flequit_model::types::project_types::MemberRole;
use flequit_model::types::task_types::TaskStatus;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_repository::repositories::project_relation_repository_trait::ProjectRelationRepository;
use flequit_repository::repositories::project_repository_trait::ProjectRepository;
use flequit_types::errors::repository_error::RepositoryError;
use flequit_web_api::{
    ApproveBrowser, AskToJoin, AskedProject, Contents, DelegatedKey, Document, DocumentId,
    DocumentSummary, DocumentVersion, Documents, Edits, JoinRequest, JoinRequests, Login, Logins,
    PreferencesContents, ProjectContents, ProjectEdit, WaitingBrowser as Waiting, WaitingBrowsers,
    WebAccess, WriteRequest, Written,
};
use tokio::sync::{Notify, watch};
use uuid::Uuid;

use crate::memory::ProjectData;
use crate::{Link, Status, Transport, TransportError, TransportNotices, WebIdentity};
use crate::{WebRepositories, connect};

/// サーバの持つ文書と、届いた要求
#[derive(Default)]
struct Fake {
    me: Cell<Option<UserId>>,
    projects: RefCell<Vec<(ProjectData, u32)>>,
    preferences: Cell<bool>,
    requests: RefCell<Vec<WriteRequest>>,
    reads: Cell<usize>,
    is_down: Cell<bool>,
    /// 書いたのに、応答を届けない回数
    lost_answers: Cell<usize>,
    /// 断る回数
    refuses: Cell<usize>,
    /// 組み立て中と答える回数
    preparing: Cell<usize>,
    /// 次の読みを、書き換えの後まで待たせる
    slow_read: RefCell<Option<Rc<Notify>>>,
    /// 次の書き込みを、合図まで待たせる
    slow_write: RefCell<Option<Rc<Notify>>>,
    notices: Notify,
    /// 参加の依頼
    asked: RefCell<Vec<AskToJoin>>,
    /// 承認された後の後始末が残っている
    is_unsettled: Cell<bool>,
    settled: Cell<usize>,
    /// 承認を待っているブラウザ
    browser: Cell<Option<Uuid>>,
    /// サインアウトか退出をしたとき、それまでに届いていた要求の数
    left_after: Cell<Option<usize>>,
}

/// どのプロジェクトの置き場としても使う
const SPACE: Uuid = Uuid::from_u128(7);

fn version(of: u32) -> DocumentVersion {
    DocumentVersion(vec![of.to_string()])
}

impl Fake {
    fn check(&self) -> Result<(), TransportError> {
        match self.is_down.get() {
            true => Err(TransportError::Unavailable("down".into())),
            false => Ok(()),
        }
    }

    /// ほかの人の変更
    fn change(&self, change: impl FnOnce(&mut ProjectData)) {
        let mut projects = self.projects.borrow_mut();
        change(&mut projects[0].0);
        projects[0].1 += 1;
    }

    fn preferences_version(&self) -> u32 {
        1 + (self.asked.borrow().len() * 10 + self.settled.get()) as u32
    }

    fn titles(&self) -> Vec<String> {
        let projects = self.projects.borrow();
        let tasks = projects[0].0.tasks.values();
        tasks.map(|task| task.title.clone()).collect()
    }
}

fn contents_of(data: &ProjectData) -> ProjectContents {
    let data = data.clone();
    ProjectContents {
        project: data.project,
        members: data.members,
        task_lists: data.task_lists.into_values().collect(),
        tags: data.tags.into_values().collect(),
        tasks: data.tasks.into_values().collect(),
        recurrence_rules: data.rules.into_values().collect(),
        task_tags: data.task_tags.into_values().collect(),
        task_assignments: data.assignments.into_values().collect(),
        task_recurrences: data.recurrences.into_values().collect(),
    }
}

struct FakeNotices(Rc<Fake>);

impl TransportNotices for FakeNotices {
    async fn changed(&mut self) -> bool {
        self.0.notices.notified().await;
        true
    }
}

impl Transport for Rc<Fake> {
    type Notices = FakeNotices;

    async fn documents(&self) -> Result<Documents, TransportError> {
        self.check()?;
        let me = self.me.get().unwrap();
        let summary = |document, of| DocumentSummary {
            document,
            version: version(of),
            space_id: matches!(document, DocumentId::Project(_)).then_some(SPACE),
        };
        let mut documents = vec![summary(DocumentId::Profile(me), 1)];
        if self.preferences.get() {
            documents.push(summary(
                DocumentId::Preferences(me),
                self.preferences_version(),
            ));
        }
        let is_preparing = self.preparing.get() > 0;
        if is_preparing {
            self.preparing.set(self.preparing.get() - 1);
        } else {
            let projects = self.projects.borrow();
            let shown = projects.iter();
            documents
                .extend(shown.map(|(data, of)| summary(DocumentId::Project(data.project.id), *of)));
        }
        Ok(Documents {
            documents,
            is_preparing,
            has_unreadable: false,
            is_unsettled: self.is_unsettled.get(),
        })
    }

    async fn document(&self, id: DocumentId) -> Result<Document, TransportError> {
        self.check()?;
        self.reads.set(self.reads.get() + 1);
        let (contents, of) = match id {
            DocumentId::Project(id) => {
                let projects = self.projects.borrow();
                let found = projects.iter().find(|(data, _)| data.project.id == id);
                let (data, of) = found.ok_or(TransportError::NotFound)?;
                (Contents::Project(Box::new(contents_of(data))), *of)
            }
            DocumentId::Profile(id) => (Contents::Profile(Box::new(user(id))), 1),
            DocumentId::Preferences(_) => {
                let nothing = PreferencesContents {
                    tag_bookmarks: Vec::new(),
                    asked: self
                        .asked
                        .borrow()
                        .iter()
                        .map(|asked| AskedProject {
                            project_id: asked.project_id,
                            is_waiting: self.settled.get() == 0,
                        })
                        .collect(),
                };
                (Contents::Preferences(nothing), self.preferences_version())
            }
        };
        let gate = self.slow_read.take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        Ok(Document {
            version: version(of),
            contents,
        })
    }

    async fn write(&self, request: &WriteRequest) -> Result<Written, TransportError> {
        self.check()?;
        let gate = self.slow_write.take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        let is_new = self
            .requests
            .borrow()
            .iter()
            .all(|one| one.id != request.id);
        self.requests.borrow_mut().push(request.clone());
        if self.refuses.get() > 0 {
            self.refuses.set(self.refuses.get() - 1);
            return Err(TransportError::Refused("no".into()));
        }
        let me = self.me.get().unwrap();
        let mut projects = self.projects.borrow_mut();
        let mut versions = Vec::new();
        for write in &request.writes {
            let Edits::Project { project_id, edits } = &write.edits else {
                versions.push(version(1));
                continue;
            };
            let place = projects
                .iter()
                .position(|(data, _)| data.project.id == *project_id);
            let place = place.unwrap_or_else(|| {
                assert_eq!(write.base, DocumentVersion::default());
                projects.push((ProjectData::new(project(me)), 0));
                projects.len() - 1
            });
            let (data, of) = &mut projects[place];
            if is_new {
                assert!(*of == 0 || write.base == version(*of), "{:?}", write.base);
                for edit in edits {
                    data.apply(edit, me, Utc::now());
                }
                *of += 1;
            }
            versions.push(version(*of));
        }
        if self.lost_answers.get() > 0 {
            self.lost_answers.set(self.lost_answers.get() - 1);
            return Err(TransportError::Unavailable("lost".into()));
        }
        Ok(Written { versions })
    }

    async fn join_requests(&self) -> Result<JoinRequests, TransportError> {
        self.check()?;
        Ok(JoinRequests::default())
    }

    async fn decline(&self, _request: &JoinRequest) -> Result<(), TransportError> {
        self.check()
    }

    async fn ask_to_join(&self, request: &AskToJoin) -> Result<(), TransportError> {
        self.check()?;
        self.asked.borrow_mut().push(request.clone());
        Ok(())
    }

    async fn withdraw(&self, id: ProjectId) -> Result<(), TransportError> {
        self.check()?;
        self.asked
            .borrow_mut()
            .retain(|asked| asked.project_id != id);
        Ok(())
    }

    async fn leave(&self, id: ProjectId) -> Result<(), TransportError> {
        self.check()?;
        let mut projects = self.projects.borrow_mut();
        let found = projects.iter().position(|(data, _)| data.project.id == id);
        projects.remove(found.ok_or(TransportError::NotFound)?);
        self.left_after.set(Some(self.requests.borrow().len()));
        Ok(())
    }

    async fn settle(&self) -> Result<(), TransportError> {
        self.check()?;
        self.settled.set(self.settled.get() + 1);
        self.is_unsettled.set(false);
        Ok(())
    }

    async fn web_access(&self) -> Result<WebAccess, TransportError> {
        self.check()?;
        let key = DelegatedKey {
            public_key: "ab".into(),
            is_approved: true,
        };
        Ok(WebAccess {
            key: Some(key),
            is_web_only: true,
        })
    }

    async fn waiting_browsers(&self) -> Result<WaitingBrowsers, TransportError> {
        self.check()?;
        let browsers = self.browser.get().into_iter().map(|id| Waiting {
            id,
            name: "Firefox".into(),
            confirmation_code: "123456 123456".into(),
            created_at: 0,
        });
        Ok(WaitingBrowsers {
            browsers: browsers.collect(),
        })
    }

    async fn approve_browser(
        &self,
        id: Uuid,
        request: &ApproveBrowser,
    ) -> Result<(), TransportError> {
        self.check()?;
        assert_eq!(self.browser.take(), Some(id));
        assert_eq!(request.confirmation_code, "123456 123456");
        Ok(())
    }

    async fn logins(&self) -> Result<Logins, TransportError> {
        self.check()?;
        let sessions = self.browser.get().into_iter().map(|id| Login {
            id,
            device_id: id,
            device_name: "Firefox".into(),
            is_browser: true,
            last_used_at: 1_000,
            is_current: false,
        });
        Ok(Logins {
            sessions: sessions.collect(),
        })
    }

    async fn end_login(&self, id: Uuid) -> Result<(), TransportError> {
        self.check()?;
        assert_eq!(self.browser.take(), Some(id));
        Ok(())
    }

    async fn sign_out(&self) -> Result<(), TransportError> {
        self.check()?;
        self.left_after.set(Some(self.requests.borrow().len()));
        Ok(())
    }

    async fn notices(&self) -> Result<FakeNotices, TransportError> {
        self.check()?;
        Ok(FakeNotices(self.clone()))
    }
}

struct NoStore;

impl SecretStore for NoStore {
    fn read_secret(&self, _name: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }

    fn write_secret(&self, _name: &str, _secret: &[u8]) -> Result<(), String> {
        Err("nothing is kept".into())
    }

    fn delete_secret(&self, _name: &str) -> Result<(), String> {
        Ok(())
    }
}

fn user(id: UserId) -> User {
    let now = Utc::now();
    User {
        id,
        handle_id: "ann".into(),
        display_name: "Ann".into(),
        email: None,
        avatar_url: None,
        bio: None,
        timezone: None,
        is_active: true,
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: id,
        signing_root: None,
        signing_keys: Vec::new(),
    }
}

fn project(owner: UserId) -> Project {
    let now = Utc::now();
    Project {
        id: ProjectId::new(),
        name: "Trip".into(),
        description: None,
        color: None,
        order_index: 0,
        is_archived: false,
        status: None,
        owner_id: Some(owner),
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: owner,
    }
}

fn task(project: ProjectId, me: UserId, title: &str) -> Task {
    let now = Utc::now();
    Task {
        id: TaskId::new(),
        project_id: project,
        list_id: Some(TaskListId::new()),
        parent_task_id: None,
        title: title.into(),
        description: None,
        status: TaskStatus::NotStarted,
        priority: 0,
        plan_start_date: None,
        plan_end_date: None,
        do_start_date: None,
        do_end_date: None,
        is_range_date: None,
        recurrence_rule: None,
        assigned_user_ids: Vec::new(),
        tag_ids: Vec::new(),
        is_habit: false,
        reminders: Vec::new(),
        series_id: None,
        order_index: 0,
        is_archived: false,
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: me,
    }
}

fn tag(me: UserId, name: &str) -> Tag {
    let now = Utc::now();
    Tag {
        id: TagId::new(),
        name: name.into(),
        color: None,
        order_index: Some(0),
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: me,
    }
}

/// 1 つのプロジェクトを持つ人のブラウザ
struct Page {
    server: Rc<Fake>,
    repositories: WebRepositories,
    me: UserId,
    project: ProjectId,
    status: watch::Receiver<Status>,
}

impl Page {
    fn new(change: impl FnOnce(&Fake, UserId)) -> (Self, Link<Rc<Fake>>) {
        let me = UserId::new();
        let server = Rc::new(Fake::default());
        server.me.set(Some(me));
        server.preferences.set(true);
        let made = ProjectData::new(project(me));
        let project = made.project.id;
        server.projects.borrow_mut().push((made, 1));
        change(&server, me);
        let identity = WebIdentity {
            user_id: me,
            root: "ab".repeat(32),
            server_url: "https://example.com/".into(),
            email: "ann@example.com".into(),
        };
        let (repositories, link) = connect(identity, server.clone());
        let page = Self {
            status: repositories.status(),
            server,
            repositories,
            me,
            project,
        };
        (page, link)
    }

    async fn save(&self, task: &Task) -> Result<(), RepositoryError> {
        let tasks = self.repositories.tasks();
        tasks
            .save(&self.project, task, &self.me, &task.updated_at)
            .await
    }

    async fn titles(&self) -> Vec<String> {
        let tasks = self.repositories.tasks().find_all(&self.project).await;
        tasks.unwrap().into_iter().map(|task| task.title).collect()
    }

    /// 送るものが無くなるまで待つ
    async fn sent(&mut self) {
        let done = self.status.wait_for(|status| !status.has_unsent);
        let _ = done.await.unwrap();
    }

    async fn sync(&self) -> Result<ServerSyncReport, ServerSyncError> {
        self.repositories
            .sync_server(&self.identity(), &HashSet::new(), &NoStore)
            .await
    }

    fn identity(&self) -> ServerIdentity {
        ServerIdentity {
            connection: self.connection(),
            user_id: self.me,
            root: String::new(),
            key_device_id: DeviceId::new(),
        }
    }

    fn connection(&self) -> ServerConnection {
        ServerConnection {
            url: "https://example.com/".into(),
            device_id: DeviceId::new(),
        }
    }

    /// 次の書き込みを待たせる
    fn hold_write(&self) -> Rc<Notify> {
        let gate = Rc::new(Notify::new());
        *self.server.slow_write.borrow_mut() = Some(gate.clone());
        gate
    }

    /// 通信の側が、できることをすべてするまで待つ
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    fn requests(&self) -> Vec<WriteRequest> {
        self.server.requests.borrow().clone()
    }
}

/// ページを開き、`act` の間だけ通信を動かす
async fn open(prepare: impl FnOnce(&Fake, UserId), act: impl AsyncFnOnce(&mut Page)) {
    let (mut page, link) = Page::new(prepare);
    link.load().await.unwrap();
    tokio::select! {
        () = link.run() => panic!("the link ended"),
        () = act(&mut page) => {}
    }
}

fn nothing(_: &Fake, _: UserId) {}

#[tokio::test]
async fn one_operation_is_one_request() {
    open(nothing, async |page| {
        let (me, id) = (page.me, page.project);
        let red = tag(me, "Red");
        page.repositories
            .tags()
            .save(&id, &red, &me, &Utc::now())
            .await
            .unwrap();
        let mut first = task(id, me, "Pack");
        first.tag_ids = vec![red.id];
        page.save(&first).await.unwrap();
        assert!(page.repositories.status().borrow().has_unsent);
        page.sent().await;
        page.save(&task(id, me, "Go")).await.unwrap();
        page.sent().await;

        let requests = page.requests();
        assert_eq!(requests.len(), 2);
        let [write] = &requests[0].writes[..] else {
            panic!("{requests:?}");
        };
        let Edits::Project { edits, .. } = &write.edits else {
            panic!("{write:?}");
        };
        assert_eq!(edits.len(), 3, "{edits:?}");
        assert_eq!(write.base, version(1));
        // 続きは、書いた後の版から。自分の書いたものは取り直さない
        assert_eq!(requests[1].writes[0].base, version(2));
        let reads = page.server.reads.get();
        page.sync().await.unwrap();
        assert_eq!(page.server.reads.get(), reads);
    })
    .await;
}

#[tokio::test]
async fn operations_made_while_sending_stay_apart() {
    open(nothing, async |page| {
        let gate = page.hold_write();
        for title in ["One", "Two", "Three"] {
            let made = task(page.project, page.me, title);
            page.save(&made).await.unwrap();
            page.settle().await;
        }
        assert!(page.requests().is_empty());
        gate.notify_one();
        page.sent().await;
        assert_eq!(page.requests().len(), 3);
        assert_eq!(page.server.titles().len(), 3);
    })
    .await;
}

#[tokio::test]
async fn a_lost_answer_is_asked_for_again() {
    open(nothing, async |page| {
        page.server.lost_answers.set(2);
        page.save(&task(page.project, page.me, "Pack"))
            .await
            .unwrap();
        page.sent().await;
        let requests = page.requests();
        assert_eq!(requests.len(), 3);
        assert!(requests.iter().all(|one| one.id == requests[0].id));
        assert_eq!(page.server.titles(), ["Pack"]);
    })
    .await;
}

#[tokio::test]
async fn nothing_can_be_changed_without_the_server() {
    open(nothing, async |page| {
        page.server.is_down.set(true);
        page.save(&task(page.project, page.me, "Pack"))
            .await
            .unwrap();
        page.status
            .wait_for(|status| !status.is_online)
            .await
            .unwrap();
        assert!(page.status.borrow().has_unsent);
        let refused = page.save(&task(page.project, page.me, "Go")).await;
        assert!(matches!(
            refused,
            Err(RepositoryError::ServerUnreachable(_))
        ));
        // 読むことはできる
        assert_eq!(page.titles().await, ["Pack"]);
        let asked = page.sync().await;
        assert!(matches!(asked, Err(ServerSyncError::Unreachable(_))));

        page.server.is_down.set(false);
        page.status
            .wait_for(|status| status.is_online && !status.has_unsent)
            .await
            .unwrap();
        assert_eq!(page.server.titles(), ["Pack"]);
        page.save(&task(page.project, page.me, "Go")).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn a_refused_change_is_taken_back_with_what_followed() {
    open(nothing, async |page| {
        let connection = page.connection();
        let mut notices = page
            .repositories
            .server_notices(&connection, &NoStore)
            .await
            .unwrap();
        let gate = page.hold_write();
        page.server.refuses.set(1);
        for title in ["Pack", "More"] {
            page.save(&task(page.project, page.me, title))
                .await
                .unwrap();
            page.settle().await;
        }
        let other = project(page.me);
        let projects = page.repositories.projects();
        projects.save(&other, &page.me, &Utc::now()).await.unwrap();
        page.settle().await;
        gate.notify_one();
        assert!(notices.changed().await);
        let report = page.sync().await.unwrap();
        // 断られたものに続く変更は送らず、関わりのないものは送る
        assert_eq!(page.requests().len(), 2);
        assert!(projects.exists(&other.id).await.unwrap());
        assert_eq!(report.refused.as_deref(), Some("the server refused: no"));
        assert_eq!(report.received.rebuilt_projects, [page.project]);
        assert!(page.titles().await.is_empty());
        assert!(!page.status.borrow().has_unsent);
        // 1 度だけ知らせ、また書ける
        assert_eq!(page.sync().await.unwrap().refused, None);
        page.save(&task(page.project, page.me, "Go")).await.unwrap();
        page.sent().await;
        assert_eq!(page.server.titles(), ["Go"]);
    })
    .await;
}

#[tokio::test]
async fn a_refused_new_project_goes_away() {
    open(nothing, async |page| {
        page.server.refuses.set(1);
        let made = project(page.me);
        let projects = page.repositories.projects();
        projects.save(&made, &page.me, &Utc::now()).await.unwrap();
        assert_eq!(projects.count().await.unwrap(), 2);
        page.sync().await.unwrap();
        assert!(!projects.exists(&made.id).await.unwrap());
        assert!(projects.exists(&page.project).await.unwrap());

        projects.save(&made, &page.me, &Utc::now()).await.unwrap();
        let first = task(made.id, page.me, "Pack");
        let tasks = page.repositories.tasks();
        tasks
            .save(&made.id, &first, &page.me, &Utc::now())
            .await
            .unwrap();
        let report = page.sync().await.unwrap();
        assert_eq!((report.refused, report.sent_items), (None, 1));
        assert!(tasks.exists(&made.id, &first.id).await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn changes_of_others_come_in_and_go_out_of_sight() {
    open(nothing, async |page| {
        let connection = page.connection();
        let mut notices = page
            .repositories
            .server_notices(&connection, &NoStore)
            .await
            .unwrap();
        let theirs = task(page.project, page.me, "Theirs");
        page.server.change(|data| {
            data.apply(&ProjectEdit::PutTask(Box::new(theirs)), page.me, Utc::now())
        });
        page.server.notices.notify_one();
        assert!(notices.changed().await);
        let report = page.sync().await.unwrap();
        assert_eq!(report.received.rebuilt_projects, [page.project]);
        assert_eq!(page.titles().await, ["Theirs"]);

        // 組み立てている間は、一覧に無いだけでは消さない
        page.server.preparing.set(7);
        page.sync().await.unwrap();
        assert_eq!(page.titles().await, ["Theirs"]);
        page.server.projects.borrow_mut().clear();
        page.sync().await.unwrap();
        assert_eq!(page.repositories.projects().count().await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn what_was_read_does_not_undo_a_change_made_meanwhile() {
    open(nothing, async |page| {
        let theirs = task(page.project, page.me, "Theirs");
        page.server.change(|data| {
            data.apply(&ProjectEdit::PutTask(Box::new(theirs)), page.me, Utc::now())
        });
        // 本物のサーバは古い版からの変更も合わせるが、偽物は合わせないので、読みの途中で版をそろえる
        let gate = Rc::new(Notify::new());
        *page.server.slow_read.borrow_mut() = Some(gate.clone());
        let mine = task(page.project, page.me, "Mine");
        let (report, ()) = tokio::join!(page.sync(), async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            page.save(&mine).await.unwrap();
            page.server.projects.borrow_mut()[0].1 = 1;
            gate.notify_one();
        });
        report.unwrap();
        assert!(page.titles().await.contains(&"Mine".to_string()));
        page.server.change(|_| {});
        page.sync().await.unwrap();
        let mut titles = page.titles().await;
        titles.sort();
        assert_eq!(titles, ["Mine", "Theirs"]);
    })
    .await;
}

#[tokio::test]
async fn loading_waits_for_what_the_server_prepares() {
    let (page, link) = Page::new(|server, _| server.preparing.set(12));
    link.load().await.unwrap();
    assert_eq!(page.repositories.projects().count().await.unwrap(), 1);
    let own = page.repositories.users().find_by_id(&page.me).await;
    assert_eq!(own.unwrap().unwrap().signing_root, Some("ab".repeat(32)));
}

#[tokio::test]
async fn trash_takes_what_is_below_and_gives_it_back() {
    open(nothing, async |page| {
        let (me, id) = (page.me, page.project);
        let red = tag(me, "Red");
        let tags = page.repositories.tags();
        tags.save(&id, &red, &me, &Utc::now()).await.unwrap();
        let mut top = task(id, me, "Top");
        top.tag_ids = vec![red.id];
        let mut child = task(id, me, "Child");
        child.parent_task_id = Some(top.id);
        let mut gone_before = task(id, me, "Gone before");
        gone_before.parent_task_id = Some(top.id);
        for one in [&top, &child, &gone_before] {
            page.save(one).await.unwrap();
        }
        let trash = &page.repositories;
        let at = |seconds| DateTime::from_timestamp(seconds, 0).unwrap();
        for (task, at) in [(&gone_before, at(1)), (&top, at(2))] {
            trash
                .delete_task_transactionally(&id, &task.id, &me, &at)
                .await
                .unwrap();
        }
        assert!(page.titles().await.is_empty());
        let again = trash
            .delete_task_transactionally(&id, &top.id, &me, &at(3))
            .await;
        assert!(matches!(again, Err(RepositoryError::NotFound(_))));

        // 子だけを戻すと、最上位に出る
        trash
            .restore_task_transactionally(&id, &child.id, &me, &at(3))
            .await
            .unwrap();
        let restored = trash.tasks().find_by_id(&id, &child.id).await.unwrap();
        assert_eq!(restored.unwrap().parent_task_id, None);
        trash
            .restore_task_transactionally(&id, &top.id, &me, &at(4))
            .await
            .unwrap();
        let shown = trash.tasks().find_by_id(&id, &top.id).await.unwrap();
        assert_eq!(shown.unwrap().tag_ids, [red.id]);
        assert_eq!(page.titles().await.len(), 2);

        trash
            .delete_tag_transactionally(&id, &red.id, &me, &at(5))
            .await
            .unwrap();
        let mut shown = trash
            .tasks()
            .find_by_id(&id, &top.id)
            .await
            .unwrap()
            .unwrap();
        assert!(shown.tag_ids.is_empty());
        // タグがゴミ箱にある間に保存しても、戻せばまた付いている
        shown.title = "Renamed".into();
        page.save(&shown).await.unwrap();
        trash
            .restore_tag_transactionally(&id, &red.id, &me, &at(6))
            .await
            .unwrap();
        let shown = trash.tasks().find_by_id(&id, &top.id).await.unwrap();
        assert_eq!(shown.unwrap().tag_ids, [red.id]);

        trash
            .delete_project_transactionally(&id, &me, &at(7))
            .await
            .unwrap();
        assert!(!trash.projects().exists(&id).await.unwrap());
        assert!(page.save(&top).await.is_err());
        trash
            .restore_project_transactionally(&id, &me, &at(8))
            .await
            .unwrap();
        // プロジェクトを戻すと、先にゴミ箱にあったものも戻る
        assert_eq!(page.titles().await.len(), 3);
        page.sent().await;
        assert_eq!(page.server.titles().len(), 3);
    })
    .await;
}

#[tokio::test]
async fn relations_follow_the_tasks() {
    open(nothing, async |page| {
        let (me, id) = (page.me, page.project);
        let one = task(id, me, "Pack");
        page.save(&one).await.unwrap();
        let now = Utc::now();
        let assignments = page.repositories.task_assignments();
        assignments.add(&id, &one.id, &me, &me, &now).await.unwrap();
        // 担当者は、タスクの保存では変わらない
        page.save(&one).await.unwrap();
        let shown = page.repositories.tasks().find_by_id(&id, &one.id).await;
        assert_eq!(shown.unwrap().unwrap().assigned_user_ids, [me]);

        let recurrences = page.repositories.task_recurrences();
        let (first, second) = (RecurrenceRuleId::new(), RecurrenceRuleId::new());
        for rule in [first, second] {
            recurrences
                .add(&id, &one.id, &rule, &me, &now)
                .await
                .unwrap();
        }
        let left = recurrences.find_relations(&id, &one.id).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].recurrence_rule_id, second);
        // 入れ替わった後に、前のものを外しても残る
        recurrences.remove(&id, &one.id, &first).await.unwrap();
        assert!(recurrences.exists(&id, &one.id).await.unwrap());
        recurrences.remove_all(&id, &one.id).await.unwrap();
        assert_eq!(recurrences.count(&id, &one.id).await.unwrap(), 0);
    })
    .await;
}

fn bookmark(page: &Page, tag: TagId, order_index: i32) -> TagBookmark {
    let now = Utc::now();
    TagBookmark {
        id: TagBookmarkId::new(),
        user_id: page.me,
        project_id: page.project,
        tag_id: tag,
        order_index,
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn a_tag_is_removed_with_its_bookmark_in_one_request() {
    open(nothing, async |page| {
        let (me, id) = (page.me, page.project);
        let red = tag(me, "Red");
        let tags = page.repositories.tags();
        tags.save(&id, &red, &me, &Utc::now()).await.unwrap();
        let bookmarks = page.repositories.tag_bookmarks();
        assert_eq!(bookmarks.get_max_order_index(&me, &id).await.unwrap(), -1);
        let pinned = bookmark(page, red.id, 3);
        bookmarks.create(&pinned).await.unwrap();
        assert_eq!(bookmarks.get_max_order_index(&me, &id).await.unwrap(), 3);
        page.sent().await;

        let tags = page.repositories.tags();
        tags.delete_with_relations(&id, &red.id).await.unwrap();
        let bookmarks = page.repositories.tag_bookmarks();
        assert!(bookmarks.find_by_user(&me).await.unwrap().is_empty());
        page.sent().await;
        let requests = page.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].writes.len(), 2);
    })
    .await;
}

#[tokio::test]
async fn nothing_is_pinned_before_the_preferences_exist() {
    open(
        |server, _| server.preferences.set(false),
        async |page| {
            let bookmarks = page.repositories.tag_bookmarks();
            let refused = bookmarks.create(&bookmark(page, TagId::new(), 0)).await;
            assert!(matches!(refused, Err(RepositoryError::InvalidOperation(_))));
        },
    )
    .await;
}

#[tokio::test]
async fn only_what_the_role_allows_is_changed() {
    let shared = |role| {
        move |server: &Fake, me: UserId| {
            let owner = UserId::new();
            server.change(|data| {
                data.project.owner_id = Some(owner);
                let edit = ProjectEdit::PutMember {
                    user_id: me,
                    role,
                    root: None,
                };
                data.apply(&edit, owner, Utc::now());
            });
        }
    };
    open(shared(MemberRole::Viewer), async |page| {
        // リストの無い、人のプロジェクトがあっても、画面を始められる
        load_all_project_trees(&page.repositories).await.unwrap();
        let refused = page.save(&task(page.project, page.me, "Pack")).await;
        assert!(matches!(refused, Err(RepositoryError::InvalidOperation(_))));
        assert!(page.titles().await.is_empty());
        assert!(!page.status.borrow().has_unsent);
    })
    .await;
    open(shared(MemberRole::Editor), async |page| {
        page.save(&task(page.project, page.me, "Pack"))
            .await
            .unwrap();
        let editor = Some(MemberRole::Editor);
        let refused = page
            .repositories
            .set_project_member(&page.project, &UserId::new(), editor, &page.me)
            .await;
        assert!(refused.is_err());
    })
    .await;
}

#[tokio::test]
async fn a_new_browser_is_approved_or_turned_away() {
    open(nothing, async |page| {
        let (web, to) = (&page.repositories, page.connection());
        assert!(
            web.waiting_browsers(&to, &NoStore)
                .await
                .unwrap()
                .is_empty()
        );
        for approves in [true, false] {
            page.server.browser.set(Some(Uuid::new_v4()));
            let waiting = web.waiting_browsers(&to, &NoStore).await.unwrap();
            let (id, code) = (&waiting[0].id, &waiting[0].confirmation_code);
            let sessions = web.server_sessions(&to, &NoStore).await.unwrap();
            assert_eq!(&sessions[0].id, id);
            assert!(sessions[0].is_browser);
            match approves {
                true => web.approve_browser(&to, id, code, &NoStore).await.unwrap(),
                false => web.end_server_session(&to, id, &NoStore).await.unwrap(),
            }
            assert_eq!(page.server.browser.get(), None);
        }
        let key = web.web_key(&to, &NoStore).await.unwrap().unwrap();
        assert!(key.is_approved && key.is_web_only);
        assert!(web.make_web_key(&to, &NoStore).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn signing_out_sends_what_is_left_first() {
    open(nothing, async |page| {
        let (web, to) = (&page.repositories, page.connection());
        page.save(&task(page.project, page.me, "Pack"))
            .await
            .unwrap();
        page.server.is_down.set(true);
        assert!(web.sign_out(&to, &NoStore).await.is_err());
        assert_eq!(page.server.left_after.get(), None);
        page.server.is_down.set(false);
        web.sign_out(&to, &NoStore).await.unwrap();
        assert_eq!(page.server.left_after.get(), Some(1));
    })
    .await;
}

#[tokio::test]
async fn joining_is_followed_until_the_owner_approves() {
    let asked = async |page: &Page| page.repositories.asked_projects(&page.me).await.unwrap();
    let act = async |page: &mut Page| {
        let web = &page.repositories;
        // 自分のプロジェクトの置き場は、招待コードに入れる
        let space = web.server_space(&page.connection(), &page.project);
        assert_eq!(space.unwrap(), Some(SPACE));

        let owner = UserId::new();
        let theirs = project(owner);
        let invite = ServerInvite {
            url: "https://example.com/".into(),
            space_id: Uuid::from_u128(8),
            project_id: theirs.id,
            owner_id: owner,
            owner_root: "cd".repeat(32),
        };
        let identity = page.identity();
        web.ask_to_join(&identity, &invite, "Ann", &NoStore)
            .await
            .unwrap();
        assert_eq!(page.server.asked.borrow()[0].display_name, "Ann");
        page.sync().await.unwrap();
        let expected = |is_waiting| {
            [Asked {
                project_id: theirs.id,
                is_waiting,
            }]
        };
        assert_eq!(asked(page).await, expected(true));

        // 承認されると、後始末を 1 度だけ頼んで、読めるようになる
        let shown = ProjectData::new(theirs.clone());
        page.server.projects.borrow_mut().push((shown, 1));
        page.server.is_unsettled.set(true);
        for _ in 0..2 {
            page.sync().await.unwrap();
        }
        assert_eq!(page.server.settled.get(), 1);
        assert_eq!(asked(page).await, expected(false));

        // 見せてもらえなくなったものは、参加しているうちに入れない
        page.server.projects.borrow_mut().pop();
        page.sync().await.unwrap();
        assert_eq!(asked(page).await, []);
        web.withdraw_join(&identity, &theirs.id, &NoStore)
            .await
            .unwrap();
        assert!(page.server.asked.borrow().is_empty());
    };
    open(nothing, act).await;
}

#[tokio::test]
async fn leaving_sends_what_is_left_first() {
    let prepare = |server: &Fake, me: UserId| {
        let mut projects = server.projects.borrow_mut();
        let data = &mut projects[0].0;
        data.project.owner_id = Some(UserId::new());
        let now = Utc::now();
        data.members.push(Member {
            id: MemberId::new(),
            user_id: me,
            role: MemberRole::Editor,
            joined_at: now,
            updated_at: now,
            deleted: false,
            updated_by: me,
        });
    };
    let act = async |page: &mut Page| {
        let (web, me, project) = (&page.repositories, page.me, page.project);
        page.save(&task(project, me, "Last")).await.unwrap();
        // 送り終えられないうちは、退出しない
        page.server.lost_answers.set(usize::MAX);
        let leave = || web.set_project_member(&project, &me, None, &me);
        assert!(matches!(
            leave().await,
            Err(RepositoryError::ServerUnreachable(_))
        ));
        assert_eq!(page.server.left_after.get(), None);
        page.server.lost_answers.set(0);
        page.sync().await.unwrap();
        leave().await.unwrap();
        let sent = page.server.requests.borrow().len();
        assert_eq!(page.server.left_after.get(), Some(sent));
        // 応答が失われてもう一度頼んでも、済んだことになる
        leave().await.unwrap();
        page.sync().await.unwrap();
        assert!(web.projects().find_all().await.unwrap().is_empty());
    };
    open(prepare, act).await;
}

/// 複数の書き込みからなる操作は、1 つの要求になるか、手元にも何も残らないか
#[tokio::test]
async fn grouped_writes_are_one_request_or_nothing() {
    open(nothing, async |page| {
        let (me, id, now) = (page.me, page.project, Utc::now());
        let write = async |writes| {
            let repositories = &page.repositories;
            repositories
                .write_transactionally(&id, writes, &me, &now)
                .await
        };
        let red = tag(me, "Red");
        let mut done = task(id, me, "Pack");
        done.tag_ids = vec![red.id];

        let failed = write(vec![
            ProjectWrite::SaveTask(Box::new(done.clone())),
            ProjectWrite::DeleteTask(TaskId::new()),
        ])
        .await;
        assert!(matches!(failed, Err(RepositoryError::NotFound(_))));
        assert!(page.titles().await.is_empty());
        assert!(!page.repositories.status().borrow().has_unsent);

        // 後の書き込みは、前の書き込みで作ったタグを見る
        write(vec![
            ProjectWrite::SaveTag(red.clone()),
            ProjectWrite::SaveTask(Box::new(done.clone())),
            ProjectWrite::AddTaskTag {
                task_id: done.id,
                tag_id: red.id,
            },
            ProjectWrite::SetTaskRecurrence {
                task_id: done.id,
                rule_id: RecurrenceRuleId::new(),
            },
            ProjectWrite::ClearTaskRecurrence(done.id),
        ])
        .await
        .unwrap();
        page.sent().await;
        assert_eq!(page.titles().await, ["Pack"]);
        let shown = page.repositories.tasks().find_by_id(&id, &done.id).await;
        assert_eq!(shown.unwrap().unwrap().tag_ids, [red.id]);
        assert_eq!(page.requests().len(), 1);
    })
    .await;
}
