//! ブラウザからの読み書きを、本物の端末が受け取るところまで確かめるテスト

use chrono::Utc;
use flequit_core::facades::{tag_facades, task_facades};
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
struct Browser<'a> {
    server: &'a Server,
    web: Web,
    actor: Principal,
}

impl<'a> Browser<'a> {
    async fn of(server: &'a Server, person: &Device) -> Self {
        let store = server.store.clone();
        Self {
            server,
            web: Web::new(store.clone(), Documents::new(store)),
            actor: principal_of(person).await,
        }
    }

    /// 署名する鍵を委ねた人のブラウザ
    async fn writing(server: &'a Server, person: &Device) -> Self {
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

    async fn project(&self, id: ProjectId) -> (DocumentVersion, ProjectContents) {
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

    async fn edit(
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

async fn task_on(device: &Device, project: &ProjectId, task: &Task) -> Task {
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
    let Contents::Preferences(PreferencesContents { tag_bookmarks }) = shown.contents else {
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
