//! ブラウザから招き、参加し、退出するテスト。アプリの人とも、アプリを使わない人とも共有できる

use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::project_facades;
use flequit_core::facades::server_sync_facades::ServerSyncError;
use flequit_core::ports::server_sharing::ServerInvite;
use flequit_core::services::server_sharing_service::{decode_invite, encode_invite};
use flequit_infrastructure_web::WebRepositories;

use super::web::Browser;
use super::web_access::LoggedIn;
use super::web_only::{Person, account_with_provider};
use super::web_storage::{Page, running};
use super::*;

/// 画面と同じ手順での、ブラウザの操作
impl Page {
    async fn join(&self, code: &str) -> Result<String, ServerSyncError> {
        server_sharing::join_with_invite(&self.repositories, &self.store, code)
            .await
            .map(|(_, fingerprint)| fingerprint)
    }

    async fn leave(&self, project: &ProjectId) -> Result<(), ServerSyncError> {
        server_sharing::leave_project(&self.repositories, &self.store, project).await
    }

    async fn shared(&self, project: &ProjectId) -> Option<ServerSharedProject> {
        let shared = server_sharing::shared_projects(&self.repositories);
        let mut shared = shared.await.unwrap().into_iter();
        shared.find(|shared| shared.project_id == *project)
    }

    async fn name_of(&self, project: &ProjectId) -> Option<String> {
        let found = project_facades::get_project(&self.repositories, project).await;
        found.unwrap().map(|project| project.name)
    }

    /// サーバの置き場の、荷の数
    async fn item_counts(&self, server: &Server, person: &Person) -> Vec<u64> {
        let spaces = server.store.visible_spaces(&person.principal()).await;
        let mut seqs: Vec<u64> = spaces
            .unwrap()
            .iter()
            .map(|space| space.version.last_seq)
            .collect();
        seqs.sort();
        seqs
    }

    async fn rename(&self, project: &ProjectId, name: &str) {
        let web: &WebRepositories = &self.repositories;
        let mut found = web.projects().find_by_id(project).await.unwrap().unwrap();
        found.name = name.into();
        let now = chrono::Utc::now();
        web.projects().save(&found, &self.me, &now).await.unwrap();
        self.sent().await;
    }
}

/// アプリの人が、画面に出た指紋を見比べて承認する
async fn approve(owner: &Device, project: &ProjectId, guest: UserId, shown: &str) {
    let (repositories, store) = (&owner.repositories, &owner.store);
    let role = MemberRole::Editor;
    server_sharing::approve_member(repositories, store, project, &guest, shown, role)
        .await
        .unwrap();
}

/// 名前の順
async fn names(device: &Device, project: &ProjectId) -> Vec<String> {
    let members = device.members(project).await.into_iter();
    let mut names: Vec<String> = members.map(|(name, _)| name).collect();
    names.sort();
    names
}

/// `person` のプロフィールを読める人の数。本人を除く
async fn viewers(server: &Server, person: &Person) -> usize {
    let me = person.principal();
    let spaces = server.store.visible_spaces(&me).await.unwrap();
    let profile = spaces
        .iter()
        .find(|space| space.is_own && space.version.kind == DocumentKind::Profile)
        .unwrap();
    let readers = server.store.readers(profile.version.space).await.unwrap();
    readers.len() - 1
}

#[tokio::test(flavor = "multi_thread")]
async fn somebody_without_the_app_joins_and_leaves() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    account_with_provider(&server).await;
    let eve = Person::new();
    let login = LoggedIn::new(&server).await;
    eve.start(&server, &login, "Eve").await;
    let eve_id = eve.principal().user;
    let code = ann.invite(&project).await;

    let (page, link) = Page::with(Browser::acting(&server, eve.principal())).await;
    running(link, async {
        // 所有者や置き場をすり替えた招待コードでは、頼まない
        let right = decode_invite(&code).unwrap();
        let own = bob.own_project().await.id;
        for wrong in [
            ServerInvite {
                owner_root: principal_hex(&bob).await,
                ..right.clone()
            },
            ServerInvite {
                space_id: uuid::Uuid::new_v4(),
                ..right.clone()
            },
            ServerInvite {
                project_id: own,
                ..right.clone()
            },
        ] {
            let refused = page.join(&encode_invite(&wrong).unwrap()).await;
            assert!(matches!(refused, Err(ServerSyncError::InviteUnusable)));
        }
        assert_eq!(viewers(&server, &eve).await, 0);

        // 承認されるまでは見えない。取り下げて、頼み直せる
        page.join(&code).await.unwrap();
        assert!(page.shared(&project).await.unwrap().is_waiting);
        assert_eq!(page.name_of(&project).await, None);
        server_sharing::withdraw(&page.repositories, &page.store, &project)
            .await
            .unwrap();
        assert_eq!(page.shared(&project).await, None);
        let requests = server_sharing::member_requests(&ann.repositories, &ann.store);
        assert_eq!(requests.await.unwrap(), []);
        assert_eq!(viewers(&server, &eve).await, 0, "nobody is asked any more");

        let shown = page.join(&code).await.unwrap();
        approve(&ann, &project, eve_id, &shown).await;
        page.sync().await;
        assert_eq!(page.name_of(&project).await.as_deref(), Some("Trip"));
        let shared = page.shared(&project).await.unwrap();
        assert!(!shared.is_waiting && !shared.is_owner);
        assert_eq!(shared.invite_code, None);

        // ほかのメンバーのアプリにも、Eve の名前と変更が届く
        page.rename(&project, "Eve's trip").await;
        for device in [&ann, &bob, &cid] {
            for _ in 0..2 {
                let report = device.sync().await.unwrap();
                assert_eq!(report.received.quarantined_changes, 0);
            }
            assert_eq!(name_of(device, &project).await, "Eve's trip");
            assert_eq!(names(device, &project).await, ["Ann", "Bob", "Cid", "Eve"]);
        }

        // 後から増えた人にも、Eve がページを開いていれば見える
        let dan = registered(&server, "Dan", "dan@example.com").await;
        join(&dan, &code).await.unwrap();
        ann.approve(&project, &dan, MemberRole::Editor).await;
        page.sync().await;
        for _ in 0..2 {
            assert_eq!(
                dan.sync().await.unwrap().received.quarantined_changes,
                0,
                "Eve's changes can be checked"
            );
        }
        assert_eq!(name_of(&dan, &project).await, "Eve's trip");
        assert!(names(&dan, &project).await.contains(&"Eve".into()));
        assert_eq!(viewers(&server, &eve).await, 4);

        page.leave(&project).await.unwrap();
        assert_eq!(page.name_of(&project).await, None);
        assert_eq!(page.shared(&project).await, None);
        assert_eq!(viewers(&server, &eve).await, 0);
        ann.sync().await;
        dan.sync().await;
        for device in [&ann, &dan] {
            assert_eq!(names(device, &project).await.len(), 4);
        }
        ann.rename(&project, "Without Eve").await;
        assert_eq!(ann.sync().await.unwrap().refused, None);
        page.sync().await;
        assert_eq!(page.name_of(&project).await, None);

        // 招き直してもらえば戻れる
        let shown = page.join(&code).await.unwrap();
        approve(&ann, &project, eve_id, &shown).await;
        page.sync().await;
        assert_eq!(page.name_of(&project).await.unwrap(), "Without Eve");
        page.rename(&project, "Eve is back").await;
        ann.sync().await;
        assert_eq!(name_of(&ann, &project).await, "Eve is back");

        // 外されたものは、参加しているうちに入れない
        sharing::set_member_role(&ann.repositories, &project, &eve_id, None)
            .await
            .unwrap();
        ann.sync().await;
        page.sync().await;
        assert_eq!(page.shared(&project).await, None);
        assert_eq!(viewers(&server, &eve).await, 0);
    })
    .await;
}

async fn principal_hex(device: &Device) -> String {
    super::calendars::principal_of(device).await.root.to_hex()
}

/// アプリも使う人が、ブラウザから招き、参加し、退出する。アプリも同じように扱う
#[tokio::test(flavor = "multi_thread")]
async fn joining_in_a_browser_counts_in_the_app_too() {
    let server = Server::start(ContentMode::Readable).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let bob = registered(&server, "Bob", "bob@example.com").await;
    let (of_ann, ann_link) = Page::open(&server, &ann).await;
    let (of_bob, bob_link) = Page::open(&server, &bob).await;
    let act = async {
        let web = &of_ann.repositories;
        let me = ann.user().await;
        let made = super::web::new_project(&me);
        project_facades::create_project(web, &made, &me)
            .await
            .unwrap();
        of_ann.sent().await;
        // 作ったばかりのプロジェクトにも招ける。アプリの招待コードと同じ
        let code = of_ann.shared(&made.id).await.unwrap().invite_code.unwrap();
        ann.sync().await;
        assert_eq!(ann.invite(&made.id).await, code);
        assert!(of_ann.join(&code).await.is_err(), "one's own project");
        assert!(of_ann.leave(&made.id).await.is_err(), "the owner stays");
        of_ann.sync().await;
        assert!(of_ann.name_of(&made.id).await.is_some());

        let shown = of_bob.join(&code).await.unwrap();
        assert!(of_bob.shared(&made.id).await.unwrap().is_waiting);
        let guest = bob.user().await;
        let role = MemberRole::Viewer;
        server_sharing::approve_member(web, &of_ann.store, &made.id, &guest, &shown, role)
            .await
            .unwrap();
        of_bob.sync().await;
        assert_eq!(of_bob.name_of(&made.id).await, Some(made.name.clone()));

        // Bob のアプリは、頼み直さなくても受け取る
        for _ in 0..2 {
            let report = bob.sync().await.unwrap();
            assert_eq!(report.received.quarantined_changes, 0);
        }
        assert_eq!(name_of(&bob, &made.id).await, made.name);
        assert!(!bob.shared(&made.id).await.unwrap().is_waiting);

        // 閲覧者も退出できる
        of_bob.leave(&made.id).await.unwrap();
        assert_eq!(of_bob.name_of(&made.id).await, None);
        bob.sync().await;
        assert_eq!(bob.shared(&made.id).await, None);
        of_ann.sync().await;
        let members = sharing::members(web, &made.id).await.unwrap();
        assert_eq!(members.len(), 1);
        // Ann のアプリは Bob の鍵を知らないままでも、Ann がブラウザで引き受けた変更は受け取る
        ann.sync().await;
        assert_eq!(ann.members(&made.id).await.len(), 1);
    };
    running(ann_link, async { running(bob_link, act).await }).await;
}

/// 所有者がアプリを使わなくても、抜けた人の変更を、後から来た人のアプリが確かめられる
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_without_the_app_vouches_for_those_who_left() {
    let server = Server::start(ContentMode::Readable).await;
    account_with_provider(&server).await;
    let eve = Person::new();
    let login = LoggedIn::new(&server).await;
    eve.start(&server, &login, "Eve").await;
    let bob = registered(&server, "Bob", "bob@example.com").await;
    let cid = registered(&server, "Cid", "cid@example.com").await;
    let (page, link) = Page::with(Browser::acting(&server, eve.principal())).await;
    running(link, async {
        let web = &page.repositories;
        let made = super::web::new_project(&page.me);
        project_facades::create_project(web, &made, &page.me)
            .await
            .unwrap();
        page.sent().await;
        let code = page.shared(&made.id).await.unwrap().invite_code.unwrap();
        let accept = async |guest: &Device| {
            let shown = join(guest, &code).await.unwrap();
            let id = guest.user().await;
            let role = MemberRole::Editor;
            server_sharing::approve_member(web, &page.store, &made.id, &id, &shown, role)
                .await
                .unwrap();
            page.sync().await;
        };
        let receive = async |guest: &Device| {
            for _ in 0..2 {
                let report = guest.sync().await.unwrap();
                assert_eq!(report.received.quarantined_changes, 0);
            }
            name_of(guest, &made.id).await
        };
        accept(&bob).await;
        assert_eq!(receive(&bob).await, made.name);
        bob.rename(&made.id, "By Bob").await;
        bob.sync().await;
        server_sharing::leave_project(&bob.repositories, &bob.store, &made.id)
            .await
            .unwrap();
        bob.sync().await;
        page.sync().await;
        assert_eq!(page.name_of(&made.id).await.unwrap(), "By Bob");

        accept(&cid).await;
        assert_eq!(receive(&cid).await, "By Bob");
        assert_eq!(names(&cid, &made.id).await, ["Cid", "Eve"]);

        // 引き受けるのは、メンバーが変わったときだけ
        let counts = page.item_counts(&server, &eve).await;
        page.sync().await;
        assert_eq!(page.item_counts(&server, &eve).await, counts);
    })
    .await;
}
