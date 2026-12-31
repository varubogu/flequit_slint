//! ブラウザからの読み書きを、本物の端末が受け取るところまで確かめるテスト

use chrono::Utc;
use flequit_core::facades::{tag_facades, task_facades};
use flequit_model::models::task_projects::project::Project;
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::{PartialTask, Task};
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{TagBookmarkId, TagId};
use flequit_server::documents::{DocumentError, Documents};
use flequit_server::store::{PageLimit, StoreError};
use flequit_server::web::{Web, WebError};
use flequit_web_api::{
    Contents, Document, DocumentId, DocumentVersion, DocumentWrite, Edits, PreferencesContents,
    PreferencesEdit, ProjectContents, ProjectEdit, WriteRequest, Written,
};
use uuid::Uuid;

use super::calendars::{device_key, principal_of, save, task};
use super::*;

/// 承認済みのブラウザ
pub struct Browser<'a> {
    pub server: &'a Server,
    pub web: Web,
    pub actor: Principal,
}

impl<'a> Browser<'a> {
    pub async fn of(server: &'a Server, person: &Device) -> Self {
        Self::acting(server, principal_of(person).await)
    }

    pub fn acting(server: &'a Server, actor: Principal) -> Self {
        let store = server.store.clone();
        Self {
            server,
            web: Web::new(store.clone(), Documents::new(store)),
            actor,
        }
    }

    /// 署名する鍵を委ねた人のブラウザ
    pub async fn writing(server: &'a Server, person: &Device) -> Self {
        let browser = Self::of(server, person).await;
        let key = server.store.web_key(&browser.actor).await.unwrap();
        let (user, by) = (browser.actor.user, device_key(person));
        let approval = KeyEntry::add(user, KeyRole::Server, key.public_key, &by);
        change_keys(server, person, &browser.actor, approval).await;
        browser
    }

    async fn list(&self) -> Vec<DocumentId> {
        let list = self.web.list(&self.actor).await.unwrap();
        assert!(!list.is_preparing && !list.has_unreadable);
        list.documents.iter().map(|shown| shown.document).collect()
    }

    async fn read(&self, id: DocumentId) -> Document {
        self.web.read(&self.actor, id).await.unwrap()
    }

    pub async fn project(&self, id: ProjectId) -> (DocumentVersion, ProjectContents) {
        let document = self.read(DocumentId::Project(id)).await;
        match document.contents {
            Contents::Project(project) => (document.version, *project),
            other => panic!("{other:?}"),
        }
    }

    async fn send(&self, request: WriteRequest) -> Result<Written, WebError> {
        let store = &self.server.store;
        self.web.write(store, &self.actor, request).await
    }

    pub async fn edit(
        &self,
        project_id: ProjectId,
        base: &DocumentVersion,
        edits: Vec<ProjectEdit>,
    ) -> Result<DocumentVersion, WebError> {
        let write = DocumentWrite {
            base: base.clone(),
            edits: Edits::Project { project_id, edits },
        };
        let written = self.send(request(vec![write])).await?;
        Ok(written.versions[0].clone())
    }
}

/// アプリでの鍵の承認と失効。ほかの端末が信じるのは、本人のプロフィールにある一覧だけ
async fn change_keys(server: &Server, person: &Device, actor: &Principal, entry: KeyEntry) {
    let users = &person.repositories.users;
    let mut user = users.find_by_id(&actor.user).await.unwrap().unwrap();
    user.signing_keys.push(entry.to_json());
    user.updated_by = actor.user;
    users.save(&user, &actor.user, &Utc::now()).await.unwrap();
    server.store.add_key_entries(actor, &[entry]).await.unwrap();
    person.sync().await;
}

fn request(writes: Vec<DocumentWrite>) -> WriteRequest {
    WriteRequest {
        id: Uuid::new_v4(),
        writes,
    }
}

fn put(task: &Task) -> Vec<ProjectEdit> {
    vec![ProjectEdit::PutTask(Box::new(task.clone()))]
}

fn is_not_found<T>(result: Result<T, WebError>) -> bool {
    matches!(
        result,
        Err(WebError::Document(DocumentError::Store(
            StoreError::NotFound
        )))
    )
}

pub async fn task_on(device: &Device, project: &ProjectId, task: &Task) -> Task {
    task_facades::get_task(&device.repositories, project, &task.id)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_browser_writes_reaches_the_apps() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let first = task(&ann, &project, "Pack").await;
    save(&ann, &first).await;
    ann.sync().await;
    let browser = Browser::writing(&server, &bob).await;

    let (seen, contents) = browser.project(project).await;
    assert_eq!(contents.project.name, "Trip");
    assert_eq!(contents.members.len(), 2);
    let mut edited = contents.tasks.into_iter().next().unwrap();
    assert_eq!(edited.title, "Pack");

    // Bob がブラウザで見ている間に、Ann がアプリで同じタスクの別の項目を直す
    let priority = PartialTask {
        priority: Some(3),
        ..PartialTask::default()
    };
    let user = ann.user().await;
    task_facades::update_task(&ann.repositories, &project, &first.id, &priority, &user)
        .await
        .unwrap();
    ann.sync().await;
    edited.title = "Pack the bags".into();
    // 書いた人は、ブラウザが何と言ってもログインしている人になる
    edited.updated_by = ann.user().await;
    let after = browser.edit(project, &seen, put(&edited)).await.unwrap();

    // 続きの変更は、取り直さずに書ける
    let mut added = task(&bob, &project, "Buy tickets").await;
    let after = browser.edit(project, &after, put(&added)).await.unwrap();
    added.title = "Buy two tickets".into();
    browser.edit(project, &after, put(&added)).await.unwrap();

    for device in [&ann, &bob, &cid] {
        let report = device.sync().await.unwrap();
        assert_eq!(report.refused, None);
        assert_eq!(report.received.quarantined_changes, 0);
        let merged = task_on(device, &project, &first).await;
        assert_eq!((&*merged.title, merged.priority), ("Pack the bags", 3));
        assert_eq!(merged.updated_by, bob.user().await);
        let added = task_on(device, &project, &added).await;
        assert_eq!(added.title, "Buy two tickets");
    }
    let (latest, contents) = browser.project(project).await;
    assert_ne!(latest, after);
    let shown = contents.tasks.iter().find(|task| task.id == first.id);
    let shown = shown.unwrap();
    assert_eq!((&*shown.title, shown.priority), ("Pack the bags", 3));

    // アプリの続きの変更も、変わらず届く
    bob.rename(&project, "Trip to Nara").await;
    bob.sync().await;
    assert_eq!(
        browser.project(project).await.1.project.name,
        "Trip to Nara"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_is_shown_only_what_its_owner_may_read() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let own = bob.own_project().await.id;
    bob.put_on_server(&own, true).await;
    bob.sync().await;
    let dan = registered(&server, "Dan", "dan@example.com").await;
    let users = [&ann, &bob, &cid, &dan].map(|device| device.user());
    let [ann_id, bob_id, cid_id, dan_id] = {
        let [a, b, c, d] = users;
        [a.await, b.await, c.await, d.await]
    };

    let of_bob = Browser::of(&server, &bob).await;
    let mut shown = of_bob.list().await;
    let mut expected = vec![
        DocumentId::Project(project),
        DocumentId::Project(own),
        DocumentId::Profile(ann_id),
        DocumentId::Profile(bob_id),
        DocumentId::Profile(cid_id),
        DocumentId::Preferences(bob_id),
    ];
    for list in [&mut shown, &mut expected] {
        list.sort_by_key(|id| format!("{id:?}"));
    }
    assert_eq!(shown, expected);
    let names = async |id| match of_bob.read(DocumentId::Profile(id)).await.contents {
        Contents::Profile(user) => {
            assert!(user.signing_root.is_none() && user.signing_keys.is_empty());
            user.display_name
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(
        (names(ann_id).await, names(cid_id).await),
        ("Ann".into(), "Cid".into())
    );

    for hidden in [
        DocumentId::Preferences(ann_id),
        DocumentId::Profile(dan_id),
        DocumentId::Project(dan.own_project().await.id),
    ] {
        assert!(is_not_found(of_bob.web.read(&of_bob.actor, hidden).await));
    }
    let of_dan = Browser::of(&server, &dan).await;
    for hidden in [DocumentId::Project(project), DocumentId::Profile(ann_id)] {
        assert!(is_not_found(of_dan.web.read(&of_dan.actor, hidden).await));
    }

    // 外された人には、すぐに見せなくなる
    ann.set_role(&project, &bob, None).await;
    ann.sync().await;
    assert!(!of_bob.list().await.contains(&DocumentId::Project(project)));
    let gone = of_bob.web.read(&of_bob.actor, DocumentId::Project(project));
    assert!(is_not_found(gone.await));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_follows_the_same_rules_as_the_apps() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let added = task(&bob, &project, "Pack").await;

    // 鍵を委ねる前は読めるだけ
    let reading = Browser::of(&server, &bob).await;
    let (seen, _) = reading.project(project).await;
    let refused = reading.edit(project, &seen, put(&added)).await;
    assert!(matches!(
        refused,
        Err(WebError::Document(DocumentError::Store(
            StoreError::NotDelegated
        )))
    ));

    // 閲覧者は書けない
    let of_cid = Browser::writing(&server, &cid).await;
    let refused = of_cid.edit(project, &seen, put(&added)).await;
    assert!(matches!(
        refused,
        Err(WebError::Document(DocumentError::Store(
            StoreError::NotAWriter
        )))
    ));

    // 編集者は、所有者にしか変えられないものを変えられない
    let of_bob = Browser::writing(&server, &bob).await;
    let (_, contents) = of_bob.project(project).await;
    let mut deleted = contents.project.clone();
    deleted.deleted = true;
    let edits = vec![ProjectEdit::PutProject(Box::new(deleted))];
    let refused = of_bob.edit(project, &seen, edits).await;
    assert!(matches!(
        refused,
        Err(WebError::Document(DocumentError::Store(
            StoreError::NotAWriter
        )))
    ));

    // 知らない版、ほかの文書のもの、読めない版、同じ文書を 2 度
    let unknown = DocumentVersion(vec!["ab".repeat(32)]);
    let refused = of_bob.edit(project, &unknown, put(&added)).await;
    assert!(matches!(
        refused,
        Err(WebError::Document(DocumentError::UnknownVersion))
    ));
    let elsewhere = Task {
        project_id: ProjectId::new(),
        ..added.clone()
    };
    let malformed = DocumentVersion(vec!["ab".into()]);
    for (base, edited) in [(&seen, &elsewhere), (&malformed, &added)] {
        let refused = of_bob.edit(project, base, put(edited)).await;
        assert!(matches!(refused, Err(WebError::Invalid(_))));
    }
    let twice = || DocumentWrite {
        base: seen.clone(),
        edits: Edits::Project {
            project_id: project,
            edits: put(&added),
        },
    };
    let refused = of_bob.send(request(vec![twice(), twice()])).await;
    assert!(matches!(refused, Err(WebError::Invalid(_))));
    assert_eq!(of_bob.project(project).await.0, seen);

    // 名前は編集者も変えられる
    let mut renamed = contents.project;
    renamed.name = "Trip to Nara".into();
    let edits = vec![ProjectEdit::PutProject(Box::new(renamed))];
    of_bob.edit(project, &seen, edits).await.unwrap();
    assert_eq!(ann.sync().await.unwrap().received.quarantined_changes, 0);
    assert_eq!(name_of(&ann, &project).await, "Trip to Nara");
}

#[tokio::test(flavor = "multi_thread")]
async fn one_operation_goes_in_whole_and_once() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, _, project) = three_people(&server).await;
    let browser = Browser::writing(&server, &bob).await;
    let user = bob.user().await;
    let (seen, _) = browser.project(project).await;
    let preferences = browser.read(DocumentId::Preferences(user)).await;
    let profile = browser.read(DocumentId::Profile(user)).await;
    let Contents::Profile(mut me) = profile.contents else {
        panic!("not a profile");
    };
    me.display_name = "Bobby".into();

    let now = Utc::now();
    let tag = Tag {
        id: TagId::new(),
        name: "outside".into(),
        color: None,
        order_index: Some(0),
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: user,
    };
    let bookmark = TagBookmark {
        id: TagBookmarkId::new(),
        user_id: user,
        project_id: project,
        tag_id: tag.id,
        order_index: 0,
        created_at: now,
        updated_at: now,
    };
    let write = |base: &DocumentVersion, edits| DocumentWrite {
        base: base.clone(),
        edits,
    };
    let pin = PreferencesEdit::PutTagBookmark(Box::new(bookmark.clone()));
    let operation = request(vec![
        write(
            &seen,
            Edits::Project {
                project_id: project,
                edits: vec![ProjectEdit::PutTag(Box::new(tag.clone()))],
            },
        ),
        write(
            &preferences.version,
            Edits::Preferences { edits: vec![pin] },
        ),
        write(&profile.version, Edits::Profile { user: me }),
    ]);
    let written = browser.send(operation.clone()).await.unwrap();
    assert_eq!(written.versions.len(), 3);
    // 送り直しても増えない
    assert_eq!(browser.send(operation.clone()).await.unwrap(), written);
    let mut other = operation;
    other.writes.pop();
    assert!(browser.send(other).await.is_err());
    let mut items = 0;
    let key = server.store.web_key(&browser.actor).await.unwrap();
    for space in server.store.status(&browser.actor).await.unwrap() {
        let page = server
            .store
            .items_after(&browser.actor, space.space, 0, PageLimit::default())
            .await
            .unwrap();
        let by_web = |item: &&flequit_server::store::StoredItem| {
            item.item.record.key == key.public_key.key_id()
        };
        items += page.items.iter().filter(by_web).count();
    }
    assert_eq!(items, 3);

    assert_eq!(bob.sync().await.unwrap().received.quarantined_changes, 0);
    let tags = tag_facades::search_tags(&bob.repositories, &project, None, None, None)
        .await
        .unwrap();
    assert!(tags.iter().any(|shown| shown.id == tag.id));
    let users = &bob.repositories.users;
    let after: User = users.find_by_id(&user).await.unwrap().unwrap();
    assert_eq!(after.display_name, "Bobby");
    // プロフィールを書いても、鍵の一覧は残る
    assert!(after.signing_root.is_some() && !after.signing_keys.is_empty());
    let shown = browser.read(DocumentId::Preferences(user)).await;
    let Contents::Preferences(PreferencesContents { tag_bookmarks, .. }) = shown.contents else {
        panic!("not preferences");
    };
    let pinned: Vec<_> = tag_bookmarks
        .iter()
        .map(|pin| (pin.id, pin.tag_id))
        .collect();
    assert_eq!(pinned, [(bookmark.id, tag.id)]);
    ann.sync().await;
    let bobs_name = ann.members(&project).await;
    assert!(bobs_name.iter().any(|(name, _)| name == "Bobby"));

    // 外すのも 1 つの変更。もう無いものを外しても、何も書かない
    let unpin = |base: &DocumentVersion| {
        request(vec![write(
            base,
            Edits::Preferences {
                edits: vec![PreferencesEdit::RemoveTagBookmark {
                    project_id: project,
                    tag_id: tag.id,
                }],
            },
        )])
    };
    let removed = browser.send(unpin(&shown.version)).await.unwrap();
    let again = browser.send(unpin(&removed.versions[0])).await.unwrap();
    assert_eq!(again, removed);
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_more_is_signed_after_the_key_is_taken_back() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, _, project) = three_people(&server).await;
    let browser = Browser::writing(&server, &bob).await;
    let (seen, _) = browser.project(project).await;
    let early = task(&bob, &project, "Early").await;
    let seen = browser.edit(project, &seen, put(&early)).await.unwrap();

    let store = &server.store;
    let key = store.web_key(&browser.actor).await.unwrap();
    let doc = SignedDocumentId::for_filename(&DocumentType::Project(project).filename());
    let last = std::collections::BTreeMap::from([(doc, 0)]);
    let (user, signer) = (browser.actor.user, key.public_key.key_id());
    let revoke = KeyEntry::revoke(user, signer, last, &device_key(&bob));
    change_keys(&server, &bob, &browser.actor, revoke).await;
    let late = task(&bob, &project, "Late").await;
    assert!(browser.edit(project, &seen, put(&late)).await.is_err());

    ann.sync().await;
    assert_eq!(task_on(&ann, &project, &early).await.title, "Early");
    // 読むのは続けられる
    assert_eq!(browser.project(project).await.0, seen);
}

pub fn new_project(owner: &UserId) -> Project {
    let now = Utc::now();
    Project {
        id: ProjectId::new(),
        name: "Made in a browser".into(),
        description: None,
        color: None,
        order_index: 1,
        is_archived: false,
        status: None,
        owner_id: Some(*owner),
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: *owner,
    }
}

fn is_refused<T>(result: &Result<T, WebError>) -> bool {
    matches!(
        result,
        Err(
            WebError::Document(DocumentError::Store(StoreError::NotAWriter)) | WebError::Invalid(_)
        )
    )
}

/// 所有者のアプリが動いていない間に、ブラウザだけで作り、招き、役割を変え、外す
#[tokio::test(flavor = "multi_thread")]
async fn a_project_is_made_and_shared_from_a_browser() {
    let server = Server::start(ContentMode::Readable).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let bob = registered(&server, "Bob", "bob@example.com").await;
    let browser = Browser::writing(&server, &ann).await;
    let (ann_id, bob_id) = (ann.user().await, bob.user().await);

    let made = new_project(&bob_id);
    let first = Task {
        project_id: made.id,
        ..task(&ann, &made.id, "Pack").await
    };
    let nowhere = DocumentVersion::default();
    let without_project = browser.edit(made.id, &nowhere, put(&first)).await;
    assert!(is_refused(&without_project));
    let mut edits = vec![ProjectEdit::PutProject(Box::new(made.clone()))];
    edits.extend(put(&first));
    let seen = browser
        .edit(made.id, &nowhere, edits.clone())
        .await
        .unwrap();
    let again = browser.edit(made.id, &nowhere, edits).await;
    assert!(matches!(
        again,
        Err(WebError::Document(DocumentError::UnknownVersion))
    ));
    let (version, contents) = browser.project(made.id).await;
    assert_eq!((version, contents.tasks.len()), (seen.clone(), 1));
    // 所有者は、ログインしている人になる
    assert_eq!(contents.project.owner_id, Some(ann_id));

    // アプリは自分のプロジェクトとして受け取り、招待コードを作れる
    ann.sync().await;
    assert_eq!(name_of(&ann, &made.id).await, "Made in a browser");
    assert_eq!(task_on(&ann, &made.id, &first).await.title, "Pack");
    ann.rename(&made.id, "Trip").await;
    assert_eq!(ann.sync().await.unwrap().refused, None);
    join(&bob, &ann.invite(&made.id).await).await.unwrap();

    let asked = browser.web.join_requests(&browser.actor).await.unwrap();
    let [request] = &asked.requests[..] else {
        panic!("{asked:?}");
    };
    assert_eq!(
        (request.project_id, request.user_id, &*request.display_name),
        (made.id, bob_id, "Bob")
    );
    // 断られても、もう一度頼める
    let guest = principal_of(&bob).await;
    let declined = browser
        .web
        .decline(&server.store, &browser.actor, made.id, &guest);
    declined.await.unwrap();
    let left = browser.web.join_requests(&browser.actor).await.unwrap();
    assert!(left.requests.is_empty());
    join(&bob, &ann.invite(&made.id).await).await.unwrap();

    let give = |role, root: Option<&str>| {
        vec![ProjectEdit::PutMember {
            user_id: bob_id,
            role,
            root: root.map(Into::into),
        }]
    };
    let (seen, _) = browser.project(made.id).await;
    for refused in [
        give(MemberRole::Owner, Some(&request.root)),
        vec![ProjectEdit::RemoveMember { user_id: ann_id }],
    ] {
        assert!(is_refused(&browser.edit(made.id, &seen, refused).await));
    }
    // 起点が分からない人や、サーバの知らない起点の人は足せない
    let stranger = "ab".repeat(32);
    for root in [None, Some(&*stranger)] {
        let refused = browser.edit(made.id, &seen, give(MemberRole::Editor, root));
        assert!(refused.await.is_err());
    }
    let seen = browser
        .edit(
            made.id,
            &seen,
            give(MemberRole::Editor, Some(&request.root)),
        )
        .await
        .unwrap();
    let asked = browser.web.join_requests(&browser.actor).await.unwrap();
    assert!(asked.requests.is_empty());

    // Ann のアプリが同期しなくても、Bob の端末は確かめて取り込める
    for _ in 0..2 {
        let report = bob.sync().await.unwrap();
        assert_eq!(report.received.quarantined_changes, 0);
    }
    assert_eq!(name_of(&bob, &made.id).await, "Trip");
    assert_eq!(task_on(&bob, &made.id, &first).await.title, "Pack");
    bob.rename(&made.id, "Bob's trip").await;
    assert_eq!(bob.sync().await.unwrap().refused, None);
    let (_, contents) = browser.project(made.id).await;
    assert_eq!(contents.project.name, "Bob's trip");

    // 編集者は、メンバーを変えられない
    let of_bob = Browser::writing(&server, &bob).await;
    let (bobs, _) = of_bob.project(made.id).await;
    let itself = of_bob.edit(
        made.id,
        &bobs,
        give(MemberRole::Editor, Some(&request.root)),
    );
    assert!(is_refused(&itself.await));
    let others = vec![ProjectEdit::PutMember {
        user_id: UserId::new(),
        role: MemberRole::Editor,
        root: Some(browser.actor.root.to_hex()),
    }];
    assert!(is_refused(&of_bob.edit(made.id, &bobs, others).await));

    let seen = browser
        .edit(made.id, &seen, give(MemberRole::Viewer, None))
        .await
        .unwrap();
    bob.sync().await;
    bob.rename(&made.id, "Bob again").await;
    bob.sync().await;
    // アプリの一覧とも食い違わない
    let access_seq = async || {
        let spaces = server.store.status(&browser.actor).await.unwrap();
        let doc = SignedDocumentId::for_filename(&DocumentType::Project(made.id).filename());
        let space = spaces.iter().find(|space| space.doc == doc).unwrap();
        space.access_seq
    };
    let before = access_seq().await;
    for _ in 0..2 {
        let report = ann.sync().await.unwrap();
        assert_eq!(report.received.quarantined_changes, 0);
    }
    assert_eq!(access_seq().await, before);
    assert_eq!(name_of(&ann, &made.id).await, "Bob's trip");
    let members = ann.members(&made.id).await;
    assert_eq!(members[1], ("Bob".to_string(), MemberRole::Viewer));

    let gone = vec![ProjectEdit::RemoveMember { user_id: bob_id }];
    browser.edit(made.id, &seen, gone).await.unwrap();
    let hidden = of_bob
        .web
        .read(&of_bob.actor, DocumentId::Project(made.id))
        .await;
    assert!(is_not_found(hidden));
    ann.sync().await;
    assert_eq!(ann.members(&made.id).await.len(), 1);
}

/// 退出した人を、退出を知らないブラウザが戻してしまわない
#[tokio::test(flavor = "multi_thread")]
async fn a_browser_does_not_bring_back_someone_who_left() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, _, project) = three_people(&server).await;
    let browser = Browser::writing(&server, &ann).await;
    let (seen, _) = browser.project(project).await;
    let bob_id = bob.user().await;
    server_sharing::leave_project(&bob.repositories, &bob.store, &project)
        .await
        .unwrap();
    let edits = vec![ProjectEdit::PutMember {
        user_id: bob_id,
        role: MemberRole::Viewer,
        root: None,
    }];
    let refused = browser.edit(project, &seen, edits.clone()).await;
    assert!(matches!(
        refused,
        Err(WebError::Document(DocumentError::Store(
            StoreError::StaleAccess
        )))
    ));
    // 退出を見た後なら、もう一度招ける
    let (seen, _) = browser.project(project).await;
    browser.edit(project, &seen, edits).await.unwrap();
    let actor = principal_of(&bob).await;
    let spaces = server.store.status(&actor).await.unwrap();
    let doc = SignedDocumentId::for_filename(&DocumentType::Project(project).filename());
    assert!(spaces.iter().any(|space| space.doc == doc));
}
