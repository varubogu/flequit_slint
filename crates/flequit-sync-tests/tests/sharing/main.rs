//! 本物のサーバと、別々の人の端末での、プロジェクトの共有のテスト

mod calendars;
mod changing_modes;
#[path = "../two_devices/support.rs"]
#[allow(dead_code)]
mod support;
mod web;
mod web_access;
mod web_joining;
mod web_only;
mod web_storage;

use flequit_core::facades::project_sharing_facades as sharing;
use flequit_core::facades::server_sharing_facades::{self as server_sharing, ServerSharedProject};
use flequit_core::facades::server_sync_facades::{self as server_sync, ServerSyncError};
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::signatures::{
    KeyEntry, KeyId, KeyRole, SecretKey, SignedDocumentId,
};
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_server::store::{ConversionLimits, NewKeys};
use flequit_sync::{
    AccessList, AccessListDraft, AccessMember, DocumentKind, ItemBody, KeyRing, Principal,
    ReceiveSecret,
};

use support::{ContentMode, Device, Server};

in_both_modes! {
    three_people_share_a_project
    nothing_is_readable_before_the_approval
    a_removed_member_stops_receiving
    a_member_leaves_and_comes_back
    the_owner_hands_the_project_over
    an_interrupted_change_is_finished_later
    every_device_of_a_person_takes_part
    a_wrong_invite_is_turned_down
    a_project_shared_through_a_folder_moves_to_the_server
    changes_of_someone_without_an_account_move_along
    a_space_made_by_a_stranger_gets_nothing
}

/// この人の端末から見た共有
trait Sharing {
    async fn named(self, name: &str) -> Self;
    async fn invite(&self, project: &ProjectId) -> String;
    async fn shared(&self, project: &ProjectId) -> Option<ServerSharedProject>;
    async fn approve(&self, project: &ProjectId, guest: &Device, role: MemberRole);
    async fn set_role(&self, project: &ProjectId, member: &Device, role: Option<MemberRole>);
    /// 所有者を先頭にした、名前と役割
    async fn members(&self, project: &ProjectId) -> Vec<(String, MemberRole)>;
}

impl Sharing for Device {
    async fn named(self, name: &str) -> Self {
        let id = self.user().await;
        let users = &self.repositories.users;
        let mut user = users.find_by_id(&id).await.unwrap().unwrap();
        user.display_name = name.into();
        user.updated_by = id;
        users.save(&user, &id, &chrono::Utc::now()).await.unwrap();
        self
    }

    async fn invite(&self, project: &ProjectId) -> String {
        self.shared(project).await.unwrap().invite_code.unwrap()
    }

    async fn shared(&self, project: &ProjectId) -> Option<ServerSharedProject> {
        server_sharing::shared_projects(&self.repositories)
            .await
            .unwrap()
            .into_iter()
            .find(|shared| shared.project_id == *project)
    }

    async fn approve(&self, project: &ProjectId, guest: &Device, role: MemberRole) {
        let id = guest.user().await;
        let requests = server_sharing::member_requests(&self.repositories, &self.store)
            .await
            .unwrap();
        let request = requests
            .iter()
            .find(|(asked, request)| asked == project && request.user_id == id);
        let shown = &request.unwrap().1.fingerprint;
        server_sharing::approve_member(&self.repositories, &self.store, project, &id, shown, role)
            .await
            .unwrap();
    }

    async fn set_role(&self, project: &ProjectId, member: &Device, role: Option<MemberRole>) {
        let id = member.user().await;
        sharing::set_member_role(&self.repositories, project, &id, role)
            .await
            .unwrap();
    }

    async fn members(&self, project: &ProjectId) -> Vec<(String, MemberRole)> {
        sharing::members(&self.repositories, project)
            .await
            .unwrap()
            .into_iter()
            .map(|member| (member.display_name, member.role))
            .collect()
    }
}

async fn registered(server: &Server, name: &'static str, email: &'static str) -> Device {
    let device = Device::of(name, email).await.named(name).await;
    device.log_in(server, "register").await.unwrap();
    device.sync().await;
    device
}

async fn join(guest: &Device, code: &str) -> Result<String, ServerSyncError> {
    server_sharing::join_with_invite(&guest.repositories, &guest.store, code)
        .await
        .map(|(_, fingerprint)| fingerprint)
}

/// Ann が所有し、Bob（編集者）と Cid（閲覧者）を招いたプロジェクト
async fn three_people(server: &Server) -> (Device, Device, Device, ProjectId) {
    let ann = registered(server, "Ann", "ann@example.com").await;
    let bob = registered(server, "Bob", "bob@example.com").await;
    let cid = registered(server, "Cid", "cid@example.com").await;
    let project = ann.own_project().await.id;
    ann.rename(&project, "Trip").await;
    ann.put_on_server(&project, true).await;
    ann.sync().await;
    let code = ann.invite(&project).await;
    join(&bob, &code).await.unwrap();
    join(&cid, &code).await.unwrap();
    ann.approve(&project, &bob, MemberRole::Editor).await;
    ann.approve(&project, &cid, MemberRole::Viewer).await;
    // 2 度目は、互いのプロフィールを受け取る
    for _ in 0..2 {
        for device in [&bob, &cid, &ann] {
            assert_eq!(device.sync().await.unwrap().refused, None);
        }
    }
    (ann, bob, cid, project)
}

async fn name_of(device: &Device, project: &ProjectId) -> String {
    device.project_name(project).await.unwrap()
}

async fn three_people_share_a_project(content: ContentMode) {
    let server = Server::start(content).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let everyone = [
        ("Ann".to_string(), MemberRole::Owner),
        ("Bob".to_string(), MemberRole::Editor),
        ("Cid".to_string(), MemberRole::Viewer),
    ];
    for device in [&ann, &bob, &cid] {
        assert_eq!(name_of(device, &project).await, "Trip");
        let mut members = device.members(&project).await;
        members[1..].sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(members, everyone);
        assert!(!device.has_unsent().await);
    }

    bob.rename(&project, "Trip to Nara").await;
    bob.sync().await;
    for device in [&ann, &cid] {
        let report = device.sync().await.unwrap();
        assert_eq!(report.received.quarantined_changes, 0);
        assert_eq!(name_of(device, &project).await, "Trip to Nara");
    }

    // 閲覧者の変更は出ていかない
    cid.rename(&project, "Cid's trip").await;
    assert_eq!(cid.sync().await.unwrap().refused, None);
    ann.sync().await;
    assert_eq!(name_of(&ann, &project).await, "Trip to Nara");
    // 編集者になると、そのときの変更も届く
    ann.set_role(&project, &cid, Some(MemberRole::Editor)).await;
    ann.sync().await;
    cid.sync().await;
    for device in [&ann, &bob] {
        device.sync().await;
        assert_eq!(name_of(device, &project).await, "Cid's trip");
    }
}

async fn nothing_is_readable_before_the_approval(content: ContentMode) {
    let server = Server::start(content).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let bob = registered(&server, "Bob", "bob@example.com").await;
    let project = ann.own_project().await.id;
    ann.put_on_server(&project, true).await;
    ann.sync().await;

    let fingerprint = join(&bob, &ann.invite(&project).await).await.unwrap();
    bob.sync().await;
    assert_eq!(bob.project_name(&project).await, None);
    let shared = bob.shared(&project).await.unwrap();
    assert!(shared.is_waiting && !shared.is_on_server && shared.name.is_none());

    let list = || server_sharing::member_requests(&ann.repositories, &ann.store);
    let requests = list().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1.display_name, "Bob");
    assert_eq!(requests[0].1.fingerprint, fingerprint);

    // 見比べたのと違う指紋では承認しない
    let id = bob.user().await;
    let (repositories, store) = (&ann.repositories, &ann.store);
    let role = MemberRole::Editor;
    let other = "0000 0000 0000 0000 0000";
    let refused =
        server_sharing::approve_member(repositories, store, &project, &id, other, role).await;
    assert!(matches!(refused, Err(ServerSyncError::Local(_))));

    // 断られても、もう一度頼める。取り下げもできる
    server_sharing::reject_member(repositories, store, &project, &id, &fingerprint)
        .await
        .unwrap();
    assert!(list().await.unwrap().is_empty());
    let code = ann.invite(&project).await;
    join(&bob, &code).await.unwrap();
    server_sharing::withdraw(&bob.repositories, &bob.store, &project)
        .await
        .unwrap();
    assert!(list().await.unwrap().is_empty());
    assert_eq!(bob.shared(&project).await, None);
    join(&bob, &code).await.unwrap();
    ann.approve(&project, &bob, role).await;
    bob.sync().await;
    assert!(bob.project_name(&project).await.is_some());
    assert!(!bob.shared(&project).await.unwrap().is_waiting);
}

async fn a_removed_member_stops_receiving(content: ContentMode) {
    let server = Server::start(content).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    ann.set_role(&project, &bob, None).await;
    ann.sync().await;
    ann.rename(&project, "Without Bob").await;
    ann.sync().await;

    bob.rename(&project, "Still here?").await;
    bob.sync().await;
    cid.sync().await;
    ann.sync().await;
    assert_eq!(name_of(&cid, &project).await, "Without Bob");
    assert_eq!(name_of(&ann, &project).await, "Without Bob");
    assert_eq!(name_of(&bob, &project).await, "Still here?");
    assert_eq!(ann.members(&project).await.len(), 2);

    // 招き直せば、また届く
    join(&bob, &ann.invite(&project).await).await.unwrap();
    ann.approve(&project, &bob, MemberRole::Viewer).await;
    bob.sync().await;
    assert_eq!(bob.members(&project).await.len(), 3);
}

/// 読めない方式で、`project` を閉じている鍵の世代と、サーバにある荷の世代
async fn epochs(server: &Server, owner: &Device, project: &ProjectId) -> (u32, Vec<u32>) {
    let users = &owner.repositories.users;
    let id = owner.user().await;
    let user = users.find_by_id(&id).await.unwrap().unwrap();
    let owner = Principal {
        user: id,
        root: KeyId::from_hex(&user.signing_root.unwrap()).unwrap(),
    };
    let doc = SignedDocumentId::for_filename(&DocumentType::Project(*project).filename());
    let store = &server.store;
    let spaces = store.status(&owner).await.unwrap();
    let space = spaces.iter().find(|space| space.doc == doc).unwrap().space;
    let items = store
        .items_after(&owner, space, 0, Default::default())
        .await
        .unwrap()
        .items;
    let items = items.iter().map(|stored| match stored.item.body {
        ItemBody::Sealed { epoch, .. } => epoch,
        ItemBody::Readable(_) => panic!("the server can read an item"),
    });
    let keys = store.space_keys(&owner, space).await.unwrap();
    (keys.epoch, items.collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_goes_does_not_get_the_next_key() {
    let server = Server::start(ContentMode::Sealed).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let (first, items) = epochs(&server, &ann, &project).await;
    assert!(!items.is_empty());

    ann.set_role(&project, &bob, None).await;
    ann.sync().await;
    ann.rename(&project, "Without Bob").await;
    ann.sync().await;
    let (second, items) = epochs(&server, &ann, &project).await;
    assert_eq!(second, first + 1);
    assert_eq!(items.last(), Some(&second), "sealed with the new key");

    // 自分から退出したときは、所有者の次の同期で変わる
    server_sharing::leave_project(&cid.repositories, &cid.store, &project)
        .await
        .unwrap();
    ann.sync().await;
    let (third, _) = epochs(&server, &ann, &project).await;
    assert_eq!(third, second + 1);
    // 何も無ければ変わらない
    ann.sync().await;
    assert_eq!(epochs(&server, &ann, &project).await.0, third);
}

/// 方式を偽るサーバには、読める中身を送らない
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_turns_readable_gets_nothing() {
    let server = Server::start(ContentMode::Sealed).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let project = ann.own_project().await.id;
    // だれの準備も待たずに、新しい置き場を readable にする
    let store = &server.store;
    store
        .set_content_target(ContentMode::Readable)
        .await
        .unwrap();
    store
        .switch_content(true, &ConversionLimits::default())
        .await
        .unwrap();
    let put = server_sync::set_project_on_server(&ann.repositories, &ann.store, &project, true);
    assert!(matches!(put.await, Err(ServerSyncError::ContentChanged)));
    assert_eq!(ann.shared(&project).await, None);
}

async fn a_member_leaves_and_comes_back(content: ContentMode) {
    let server = Server::start(content).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    // 閲覧者も退出できる
    server_sharing::leave_project(&cid.repositories, &cid.store, &project)
        .await
        .unwrap();
    assert!(cid.shared(&project).await.is_none());
    assert!(cid.project_name(&project).await.is_some(), "kept here");
    ann.sync().await;
    bob.sync().await;
    for device in [&ann, &bob] {
        assert_eq!(device.members(&project).await.len(), 2);
    }
    ann.rename(&project, "After Cid").await;
    ann.sync().await;
    cid.sync().await;
    assert_eq!(name_of(&cid, &project).await, "Trip");

    // 所有者が退出に気付く前に承認しても戻れる
    server_sharing::leave_project(&bob.repositories, &bob.store, &project)
        .await
        .unwrap();
    join(&bob, &ann.invite(&project).await).await.unwrap();
    ann.approve(&project, &bob, MemberRole::Editor).await;
    bob.sync().await;
    bob.rename(&project, "Bob is back").await;
    bob.sync().await;
    ann.sync().await;
    assert_eq!(name_of(&ann, &project).await, "Bob is back");
}

async fn the_owner_hands_the_project_over(content: ContentMode) {
    let server = Server::start(content).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let leave = server_sharing::leave_project(&ann.repositories, &ann.store, &project).await;
    assert!(leave.is_err(), "the owner hands over first");
    let bob_id = bob.user().await;
    server_sharing::transfer_ownership(&ann.repositories, &ann.store, &project, &bob_id)
        .await
        .unwrap();
    bob.sync().await;
    cid.sync().await;
    assert!(bob.shared(&project).await.unwrap().invite_code.is_some());
    assert!(ann.shared(&project).await.unwrap().invite_code.is_none());

    // 新しい所有者が管理し、前の所有者は編集者として続ける
    ann.rename(&project, "Ann edits").await;
    ann.sync().await;
    bob.set_role(&project, &cid, None).await;
    bob.sync().await;
    assert_eq!(name_of(&bob, &project).await, "Ann edits");
    let dan = registered(&server, "Dan", "dan@example.com").await;
    join(&dan, &bob.invite(&project).await).await.unwrap();
    bob.approve(&project, &dan, MemberRole::Editor).await;
    // プロフィールは、互いにメンバーと知ってから見せ合う
    for device in [&ann, &dan, &ann] {
        device.sync().await;
    }
    for device in [&ann, &bob, &dan] {
        let mut names: Vec<_> = device.members(&project).await.into_iter().collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        let expected = [
            ("Ann".to_string(), MemberRole::Editor),
            ("Bob".to_string(), MemberRole::Owner),
            ("Dan".to_string(), MemberRole::Editor),
        ];
        assert_eq!(names, expected);
    }
    dan.rename(&project, "Dan edits").await;
    dan.sync().await;
    ann.sync().await;
    assert_eq!(name_of(&ann, &project).await, "Dan edits");
}

async fn an_interrupted_change_is_finished_later(content: ContentMode) {
    let mut server = Server::start(content).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    server.stop().await;
    ann.set_role(&project, &cid, None).await;
    assert!(ann.try_sync().await.is_err());
    let left = server_sharing::leave_project(&bob.repositories, &bob.store, &project).await;
    assert!(matches!(left, Err(ServerSyncError::Unreachable(_))));

    server.resume().await;
    let ann = ann.restart().await;
    let bob = bob.restart().await;
    bob.sync().await;
    ann.sync().await;
    assert_eq!(ann.members(&project).await.len(), 1);
    ann.rename(&project, "Alone").await;
    ann.sync().await;
    for device in [&bob, &cid] {
        device.sync().await;
        assert_eq!(name_of(device, &project).await, "Trip");
    }
}

async fn every_device_of_a_person_takes_part(content: ContentMode) {
    let server = Server::start(content).await;
    let (ann, bob, _cid, project) = three_people(&server).await;
    let mut seconds = Vec::new();
    for (first, email) in [(&ann, "ann@example.com"), (&bob, "bob@example.com")] {
        let second = Device::of("second", email).await;
        second.log_in(&server, "authorize").await.unwrap();
        let code = second.confirmation_code().await.unwrap();
        let pending = server_sync::pending_devices(&first.repositories, &first.store)
            .await
            .unwrap();
        server_sync::approve_device(&first.repositories, &first.store, &pending[0].id, &code)
            .await
            .unwrap();
        first.sync().await;
        second.sync().await;
        assert_eq!(name_of(&second, &project).await, "Trip");
        seconds.push(second);
    }
    let [ann2, bob2] = &seconds[..] else {
        unreachable!()
    };
    bob2.sync().await;
    bob2.rename(&project, "From the second").await;
    bob2.sync().await;
    // どちらの端末からもメンバーを変えられる。先を越されても、受け取り直して続ける
    ann2.set_role(&project, &bob, Some(MemberRole::Viewer))
        .await;
    ann2.sync().await;
    assert_eq!(name_of(ann2, &project).await, "From the second");
    ann.sync().await;
    bob.sync().await;
    let roles = bob.members(&project).await;
    assert!(roles.contains(&("Bob".into(), MemberRole::Viewer)));
    ann.set_role(&project, &bob, Some(MemberRole::Editor)).await;
    let (first, second) = tokio::join!(ann.try_sync(), ann2.try_sync());
    assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");
    for device in [&ann, ann2] {
        device.sync().await;
        assert!(!device.has_unsent().await);
    }
}

async fn a_wrong_invite_is_turned_down(content: ContentMode) {
    let server = Server::start(content).await;
    let elsewhere = Server::start(content).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let bob = registered(&elsewhere, "Bob", "bob@example.com").await;
    let project = ann.own_project().await.id;
    ann.put_on_server(&project, true).await;
    ann.sync().await;
    let code = ann.invite(&project).await;
    assert!(matches!(
        join(&bob, &code).await,
        Err(ServerSyncError::OtherServer(url)) if url == server.url
    ));
    assert!(matches!(
        join(&bob, "FLQS1-ABCD").await,
        Err(ServerSyncError::InviteUnusable)
    ));
    // 載せるのをやめたプロジェクト
    let cid = registered(&server, "Cid", "cid@example.com").await;
    ann.put_on_server(&project, false).await;
    assert!(matches!(
        join(&cid, &code).await,
        Err(ServerSyncError::InviteUnusable)
    ));
}

/// 共有フォルダで共有していたプロジェクトを、所有者がサーバへも載せる
async fn a_project_shared_through_a_folder_moves_to_the_server(content: ContentMode) {
    let server = Server::start(content).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let bob = registered(&server, "Bob", "bob@example.com").await;
    let project = ann.own_project().await.id;
    let folder = tempfile::TempDir::new().unwrap();
    let shared = sharing::SharedFolder {
        project_id: project,
        folder: folder.path().into(),
    };
    let code = sharing::share_project(&ann.repositories, &project, folder.path())
        .await
        .unwrap();
    sharing::join_with_invite(&bob.repositories, &code, folder.path())
        .await
        .unwrap();
    let id = bob.user().await;
    sharing::approve_member(&ann.repositories, &shared, &id, MemberRole::Editor)
        .await
        .unwrap();
    sharing::sync_shared(&bob.repositories, &shared)
        .await
        .unwrap();
    bob.rename(&project, "Bob in the folder").await;
    sharing::sync_shared(&bob.repositories, &shared)
        .await
        .unwrap();
    sharing::sync_shared(&ann.repositories, &shared)
        .await
        .unwrap();
    assert_eq!(name_of(&ann, &project).await, "Bob in the folder");

    ann.put_on_server(&project, true).await;
    assert_eq!(ann.sync().await.unwrap().refused, None);
    bob.sync().await;
    assert!(bob.shared(&project).await.unwrap().is_on_server);
    ann.rename(&project, "Now on the server").await;
    ann.sync().await;
    bob.sync().await;
    assert_eq!(name_of(&bob, &project).await, "Now on the server");
    if content == ContentMode::Readable {
        calendars::shows_a_task_of(&server, &bob, &project).await;
    }
}

/// サーバに登録していない人の鍵は、所有者が届ける。効かない項目が混ざっていても、その人の変更は載る
async fn changes_of_someone_without_an_account_move_along(content: ContentMode) {
    let server = Server::start(content).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let bob = Device::of("Bob", "bob@example.com")
        .await
        .named("Bob")
        .await;
    bob.set_up_signing().await;
    let bob_principal = calendars::principal_of(&bob).await;
    let web = SecretKey::generate();
    let web_key = KeyEntry::add(
        bob_principal.user,
        KeyRole::Server,
        web.public_key(),
        &calendars::device_key(&bob),
    );
    let sneaked_in = SecretKey::generate().public_key();
    let by_web = KeyEntry::add(bob_principal.user, KeyRole::Device, sneaked_in, &web);
    let users = &bob.repositories.users;
    let id = bob_principal.user;
    let mut user = users.find_by_id(&id).await.unwrap().unwrap();
    user.signing_keys
        .extend([web_key.to_json(), by_web.to_json()]);
    users.save(&user, &id, &chrono::Utc::now()).await.unwrap();

    let project = ann.own_project().await.id;
    let folder = tempfile::TempDir::new().unwrap();
    let shared = sharing::SharedFolder {
        project_id: project,
        folder: folder.path().into(),
    };
    let code = sharing::share_project(&ann.repositories, &project, folder.path())
        .await
        .unwrap();
    sharing::join_with_invite(&bob.repositories, &code, folder.path())
        .await
        .unwrap();
    sharing::approve_member(&ann.repositories, &shared, &id, MemberRole::Editor)
        .await
        .unwrap();
    let sync = async |device: &Device| {
        sharing::sync_shared(&device.repositories, &shared)
            .await
            .unwrap();
    };
    sync(&bob).await;
    bob.rename(&project, "Bob in the folder").await;
    sync(&bob).await;
    sync(&ann).await;
    assert_eq!(name_of(&ann, &project).await, "Bob in the folder");

    ann.put_on_server(&project, true).await;
    assert_eq!(ann.sync().await.unwrap().refused, None);
    let on_server = server.store.key_entries(&bob_principal).await.unwrap();
    assert!(on_server.contains(&web_key));
    assert!(!on_server.contains(&by_web));

    // 後から登録しても、もう自分あてに渡されている
    bob.log_in(&server, "register").await.unwrap();
    bob.sync().await;
    assert!(bob.shared(&project).await.unwrap().is_on_server);
    ann.rename(&project, "Now on the server").await;
    ann.sync().await;
    bob.sync().await;
    assert_eq!(name_of(&bob, &project).await, "Now on the server");
}

/// ほかの人が勝手に作った置き場には、何も送らない
async fn a_space_made_by_a_stranger_gets_nothing(content: ContentMode) {
    let server = Server::start(content).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let project = ann.own_project().await.id;
    let users = &ann.repositories.users;
    let user = users.find_by_id(&ann.user().await).await.unwrap().unwrap();
    let ann_principal = Principal {
        user: user.id,
        root: KeyId::from_hex(&user.signing_root.unwrap()).unwrap(),
    };

    let (recovery, key) = (SecretKey::generate(), SecretKey::generate());
    let mallory = Principal {
        user: UserId::new(),
        root: recovery.key_id(),
    };
    let receive = ReceiveSecret::generate();
    let entries = [
        KeyEntry::root(mallory.user, &recovery),
        KeyEntry::add(mallory.user, KeyRole::Device, key.public_key(), &recovery),
        KeyEntry::receive(mallory.user, receive.public_key(), &key),
    ];
    let store = &server.store;
    store.add_key_entries(&mallory, &entries).await.unwrap();
    let as_editor = |principal| AccessMember {
        principal,
        role: MemberRole::Editor,
    };
    let mut spaces = Vec::new();
    for (doc_type, kind) in [
        (DocumentType::Project(project), DocumentKind::Project),
        (DocumentType::Profile(user.id), DocumentKind::Profile),
    ] {
        let doc = SignedDocumentId::for_filename(&doc_type.filename());
        let space = store
            .create_space(&mallory, doc, kind, content)
            .await
            .unwrap();
        spaces.push(space);
        // Mallory だけが知っている鍵
        let keys = (content == ContentMode::Sealed).then(|| {
            let ring = KeyRing::create(space);
            let wraps = vec![ring.wrap_for(&receive.public_key()).unwrap()];
            let previous = None;
            (ring.epoch(), NewKeys { previous, wraps })
        });
        let draft = |owner, member| AccessListDraft {
            space,
            doc,
            owner,
            members: vec![as_editor(member)],
            content,
            key_epoch: keys.as_ref().map(|(epoch, _)| *epoch),
        };
        let first = AccessList::sign(&key, None, draft(mallory, ann_principal)).unwrap();
        store
            .put_access(&mallory, &first, keys.as_ref().map(|(_, keys)| keys))
            .await
            .unwrap();
        for is_given in [false, true] {
            if is_given {
                let next = AccessList::sign(&key, Some(&first), draft(ann_principal, mallory));
                store
                    .put_access(&mallory, &next.unwrap(), None)
                    .await
                    .unwrap();
            }
            ann.sync().await;
            ann.rename(&project, "Private").await;
            ann.sync().await;
        }
    }
    assert_eq!(ann.shared(&project).await, None, "not put on the server");
    for space in spaces {
        let page = store
            .items_after(&ann_principal, space, 0, Default::default())
            .await
            .unwrap();
        assert!(page.items.is_empty());
    }
}
