//! ブラウザの保存を、本物のサーバと端末につないで確かめるテスト
//!
//! HTTP の部分は通らない。サーバの側は `flequit-server` の、ブラウザの側は `BrowserTransport` のテストで確かめる。

use std::collections::HashSet;

use chrono::Utc;
use flequit_core::facades::{
    initialization_facades, project_facades, tag_bookmark_facades, tag_facades, task_facades,
    user_facades,
};
use flequit_core::ports::server_sync::{ServerNotices, ServerSyncReport};
use flequit_infrastructure_web::{
    Link, Transport, TransportError, TransportNotices, WebIdentity, WebRepositories, connect,
};
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::{PartialTask, Task};
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::types::id_types::{TagBookmarkId, TagId};
use flequit_server::documents::DocumentError;
use flequit_server::store::{Notices, StoreError};
use flequit_server::web::WebError;
use flequit_web_api::{
    ApproveBrowser, AskToJoin, Document, DocumentId, Documents, JoinRequest, JoinRequests, Logins,
    WaitingBrowsers, WebAccess, WriteRequest, Written,
};

use uuid::Uuid;

use super::calendars::{save, task};
use super::support::MemoryStore;
use super::web::{Browser, new_project, task_on};
use super::*;

pub struct Direct<'a>(Browser<'a>);

pub struct DirectNotices(Notices);

impl TransportNotices for DirectNotices {
    async fn changed(&mut self) -> bool {
        self.0.next().await.is_some()
    }
}

fn meaning(error: WebError) -> TransportError {
    match error {
        WebError::Document(DocumentError::NotReady) => {
            TransportError::Unavailable("not ready".into())
        }
        WebError::Document(DocumentError::Store(StoreError::NotFound)) => TransportError::NotFound,
        error => TransportError::Refused(error.to_string()),
    }
}

impl Transport for Direct<'_> {
    type Notices = DirectNotices;

    async fn documents(&self) -> Result<Documents, TransportError> {
        self.0.web.list(&self.0.actor).await.map_err(meaning)
    }

    async fn document(&self, id: DocumentId) -> Result<Document, TransportError> {
        self.0.web.read(&self.0.actor, id).await.map_err(meaning)
    }

    async fn write(&self, request: &WriteRequest) -> Result<Written, TransportError> {
        let (web, store) = (&self.0.web, &self.0.server.store);
        let written = web.write(store, &self.0.actor, request.clone()).await;
        written.map_err(meaning)
    }

    async fn join_requests(&self) -> Result<JoinRequests, TransportError> {
        let requests = self.0.web.join_requests(&self.0.actor).await;
        requests.map_err(meaning)
    }

    async fn decline(&self, request: &JoinRequest) -> Result<(), TransportError> {
        let requester = Principal {
            user: request.user_id,
            root: KeyId::from_hex(&request.root).unwrap(),
        };
        let store = &self.0.server.store;
        let declined = self
            .0
            .web
            .decline(store, &self.0.actor, request.project_id, &requester);
        declined.await.map_err(meaning)
    }

    async fn ask_to_join(&self, request: &AskToJoin) -> Result<(), TransportError> {
        let store = &self.0.server.store;
        let asked = self.0.web.ask_to_join(store, &self.0.actor, request);
        asked.await.map_err(meaning)
    }

    async fn withdraw(&self, id: ProjectId) -> Result<(), TransportError> {
        let withdrawn = self.0.web.withdraw(&self.0.server.store, &self.0.actor, id);
        withdrawn.await.map_err(meaning)
    }

    async fn leave(&self, id: ProjectId) -> Result<(), TransportError> {
        let left = self.0.web.leave(&self.0.server.store, &self.0.actor, id);
        left.await.map_err(meaning)
    }

    async fn settle(&self) -> Result<(), TransportError> {
        let settled = self.0.web.settle(&self.0.server.store, &self.0.actor);
        settled.await.map_err(meaning)
    }

    async fn web_access(&self) -> Result<WebAccess, TransportError> {
        Err(TransportError::NotFound)
    }

    async fn waiting_browsers(&self) -> Result<WaitingBrowsers, TransportError> {
        Err(TransportError::NotFound)
    }

    async fn approve_browser(&self, _: Uuid, _: &ApproveBrowser) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn logins(&self) -> Result<Logins, TransportError> {
        Err(TransportError::NotFound)
    }

    async fn end_login(&self, _: Uuid) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn sign_out(&self) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn notices(&self) -> Result<DirectNotices, TransportError> {
        Ok(DirectNotices(self.0.server.store.notices()))
    }
}

/// `person` が開いているページ
pub struct Page {
    pub repositories: WebRepositories,
    pub store: MemoryStore,
    pub me: UserId,
}

impl Page {
    pub async fn open<'a>(server: &'a Server, person: &Device) -> (Self, Link<Direct<'a>>) {
        Self::with(Browser::writing(server, person).await).await
    }

    pub async fn with(browser: Browser<'_>) -> (Self, Link<Direct<'_>>) {
        let me = browser.actor.user;
        let identity = WebIdentity {
            user_id: browser.actor.user,
            root: browser.actor.root.to_hex(),
            server_url: browser.server.url.clone(),
            email: "person@example.com".into(),
        };
        let (repositories, link) = connect(identity, Direct(browser));
        link.load().await.unwrap();
        let page = Self {
            me,
            repositories,
            store: MemoryStore::default(),
        };
        (page, link)
    }

    /// 画面と同じ流れの同期
    pub async fn sync(&self) -> ServerSyncReport {
        server_sync::sync_now(&self.repositories, &self.store, &HashSet::new(), false)
            .await
            .unwrap()
            .unwrap()
    }

    pub async fn sent(&self) {
        let report = self.sync().await;
        assert_eq!(report.refused, None);
        let status = *self.repositories.status().borrow();
        assert!(status.is_online && !status.has_unsent);
    }

    async fn task(&self, project: &ProjectId, id: &Task) -> Option<Task> {
        task_facades::get_task(&self.repositories, project, &id.id)
            .await
            .unwrap()
    }
}

/// `act` の間だけ、通信を動かす
pub async fn running(link: Link<Direct<'_>>, act: impl Future<Output = ()>) {
    tokio::select! {
        () = link.run() => panic!("the link ended"),
        () = act => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_browser_works_on_the_same_data_as_the_apps() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, _, project) = three_people(&server).await;
    let first = task(&ann, &project, "Pack").await;
    save(&ann, &first).await;
    ann.sync().await;
    let (page, link) = Page::open(&server, &bob).await;
    let web = &page.repositories;
    running(link, async {
        // 画面を始めても、最初のデータは作らない
        let before = web.projects_shown().await;
        let trees = initialization_facades::load_all_project_trees(web)
            .await
            .unwrap();
        assert_eq!(trees.len(), before);
        assert!(!web.status().borrow().has_unsent);

        let now = Utc::now();
        let red = Tag {
            id: TagId::new(),
            name: "Red".into(),
            color: None,
            order_index: Some(0),
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: page.me,
        };
        tag_facades::create_tag(web, &project, &red, &page.me)
            .await
            .unwrap();
        let made = Task {
            tag_ids: vec![red.id],
            ..task(&bob, &project, "Book").await
        };
        task_facades::create_task(web, &project, &made, &page.me)
            .await
            .unwrap();
        let patch = PartialTask {
            title: Some("Pack bags".into()),
            ..PartialTask::default()
        };
        task_facades::update_task(web, &project, &first.id, &patch, &page.me)
            .await
            .unwrap();
        let pinned = TagBookmark {
            id: TagBookmarkId::new(),
            user_id: page.me,
            project_id: project,
            tag_id: red.id,
            order_index: 0,
            created_at: now,
            updated_at: now,
        };
        tag_bookmark_facades::create_bookmark(web, &pinned)
            .await
            .unwrap();
        let mut own = user_facades::get_user(web, &page.me)
            .await
            .unwrap()
            .unwrap();
        own.display_name = "Bobby".into();
        user_facades::update_user(web, &own).await.unwrap();
        page.sent().await;

        bob.sync().await;
        let pins = tag_bookmark_facades::list_bookmarks_by_user(&bob.repositories, &page.me);
        assert_eq!(pins.await.unwrap().len(), 1);
        for device in [&ann, &bob] {
            for _ in 0..2 {
                let report = device.sync().await.unwrap();
                assert_eq!(report.received.quarantined_changes, 0);
            }
            assert_eq!(task_on(device, &project, &first).await.title, "Pack bags");
            assert_eq!(task_on(device, &project, &made).await.tag_ids, [red.id]);
            let user = device.repositories.users.find_by_id(&page.me).await;
            let user = user.unwrap().unwrap();
            assert_eq!(user.display_name, "Bobby");
            assert!(user.signing_root.is_some() && !user.signing_keys.is_empty());
        }

        // アプリでの変更は、合図の後に画面へ届く
        let mut notices = server_sync::notices(web, &page.store)
            .await
            .unwrap()
            .unwrap();
        task_facades::delete_task(
            &ann.repositories,
            &project,
            &made.id,
            &ann.user().await,
            &Utc::now(),
        )
        .await
        .unwrap();
        ann.sync().await;
        assert!(notices.changed().await);
        page.sync().await;
        assert!(page.task(&project, &made).await.is_none());
        // ゴミ箱から戻すと、アプリにも戻る
        task_facades::restore_task(web, &project, &made.id, &page.me, &Utc::now())
            .await
            .unwrap();
        page.sent().await;
        ann.sync().await;
        assert_eq!(task_on(&ann, &project, &made).await.tag_ids, [red.id]);
    })
    .await;
}

/// 画面に出るプロジェクトの数
trait Shown {
    async fn projects_shown(&self) -> usize;
}

impl Shown for WebRepositories {
    async fn projects_shown(&self) -> usize {
        let all = project_facades::search_projects(self, None, None, None, None, None, None);
        all.await.unwrap().len()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_is_made_and_shared_with_the_same_steps_as_in_the_app() {
    let server = Server::start(ContentMode::Readable).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let bob = registered(&server, "Bob", "bob@example.com").await;
    let (page, link) = Page::open(&server, &ann).await;
    let web = &page.repositories;
    running(link, async {
        let made = new_project(&page.me);
        project_facades::create_project(web, &made, &page.me)
            .await
            .unwrap();
        page.sent().await;
        ann.sync().await;
        join(&bob, &ann.invite(&made.id).await).await.unwrap();

        let requests = server_sharing::member_requests(web, &page.store)
            .await
            .unwrap();
        let [(asked, request)] = &requests[..] else {
            panic!("{requests:?}");
        };
        assert_eq!((*asked, &*request.display_name), (made.id, "Bob"));
        // アプリと同じ指紋を見比べられる
        let in_app = server_sharing::member_requests(&ann.repositories, &ann.store)
            .await
            .unwrap();
        assert_eq!(request.fingerprint, in_app[0].1.fingerprint);
        let guest = request.user_id;
        server_sharing::approve_member(
            web,
            &page.store,
            &made.id,
            &guest,
            &request.fingerprint,
            MemberRole::Editor,
        )
        .await
        .unwrap();
        page.sent().await;
        bob.sync().await;
        assert_eq!(name_of(&bob, &made.id).await, made.name);

        // Bob のプロフィールは、メンバーになった後に届く
        page.sync().await;
        let members = sharing::members(web, &made.id).await.unwrap();
        let names: Vec<_> = members.iter().map(|one| &*one.display_name).collect();
        assert_eq!(names, ["Ann", "Bob"]);

        sharing::set_member_role(web, &made.id, &guest, None)
            .await
            .unwrap();
        page.sent().await;
        bob.sync().await;
        bob.rename(&made.id, "Not any more").await;
        bob.sync().await;
        page.sync().await;
        let shown = project_facades::get_project(web, &made.id).await.unwrap();
        assert_eq!(shown.unwrap().name, made.name);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_can_open_the_browser() {
    let server = Server::start(ContentMode::Readable).await;
    let (_, _, cid, project) = three_people(&server).await;
    let (page, link) = Page::open(&server, &cid).await;
    let web = &page.repositories;
    running(link, async {
        let trees = initialization_facades::load_all_project_trees(web)
            .await
            .unwrap();
        assert!(trees.iter().any(|shown| shown.id == project));
        let made = task(&cid, &project, "Mine").await;
        let refused = task_facades::create_task(web, &project, &made, &page.me).await;
        assert!(refused.is_err());
        page.sent().await;
        assert!(page.task(&project, &made).await.is_none());
    })
    .await;
}
