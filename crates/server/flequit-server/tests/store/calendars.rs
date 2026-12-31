//! 予定表の配信の設定と、サーバでの文書の組み立てのテスト

use std::time::Duration;

use automerge::transaction::Transactable;
use automerge::{AutoCommit, ObjType, ROOT, ReadDoc};
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::signatures::SignedDocumentId;
use flequit_model::types::id_types::ProjectId;
use flequit_server::documents::{Contents, DocumentError, Documents};
use flequit_server::store::AssembledCopy;
use flequit_sync::api::{CalendarFeedSettings, MAX_CALENDAR_FEEDS};

use super::*;

const PATIENCE: Duration = Duration::from_secs(60);

fn settings(name: &str) -> CalendarFeedSettings {
    CalendarFeedSettings {
        name: name.into(),
        query: "a very private search".into(),
        timezone: "Asia/Tokyo".into(),
    }
}

pub async fn calendar_settings_are_checked_and_belong_to_one_person(database: &TestDatabase) {
    let store = database.store().await;
    let ann = Person::registered(&store).await.principal;
    let bob = Person::registered(&store).await.principal;

    let refused = [
        settings(" "),
        settings(&"long".repeat(100)),
        CalendarFeedSettings {
            query: "q".repeat(9_000),
            ..settings("Work")
        },
        // サーバのある場所の時刻や、知らない名前では作らない
        CalendarFeedSettings {
            timezone: "system".into(),
            ..settings("Work")
        },
        CalendarFeedSettings {
            timezone: "Asia/Atlantis".into(),
            ..settings("Work")
        },
    ];
    for settings in refused {
        let made = store.create_calendar_feed(&ann, &settings).await;
        assert!(matches!(made, Err(StoreError::Invalid(_))), "{settings:?}");
    }

    let mut first = None;
    for _ in 0..MAX_CALENDAR_FEEDS {
        let made = store.create_calendar_feed(&ann, &settings("Work")).await;
        first.get_or_insert(made.unwrap());
    }
    let more = store.create_calendar_feed(&ann, &settings("Work")).await;
    assert!(matches!(more, Err(StoreError::NotAllowed(_))));
    store
        .create_calendar_feed(&bob, &settings("Home"))
        .await
        .unwrap();
    assert_eq!(store.content_status().await.unwrap().calendar_feeds, 21);

    let (id, token) = first.unwrap();
    let theirs = [
        store
            .change_calendar_feed(&bob, id, &settings("Mine"))
            .await,
        store.rotate_calendar_feed(&bob, id).await.map(drop),
        store.delete_calendar_feed(&bob, id).await,
    ];
    assert!(
        theirs
            .iter()
            .all(|result| matches!(result, Err(StoreError::NotFound)))
    );
    let changed = settings("Everything");
    store
        .change_calendar_feed(&ann, id, &changed)
        .await
        .unwrap();
    let feed = store.calendar_feed_at(&token).await.unwrap();
    assert_eq!((feed.id, feed.owner), (id, ann));
    assert_eq!(feed.settings, changed);
    store.delete_calendar_feed(&ann, id).await.unwrap();
    let gone = store.calendar_feed_at(&token).await;
    assert!(matches!(gone, Err(StoreError::NotFound)));
    store.close().await.unwrap();
}

pub async fn nothing_in_the_database_gives_a_calendar_away(database: &TestDatabase) {
    let store = database.store().await;
    let ann = Person::registered(&store).await;
    let (_, token) = store
        .create_calendar_feed(&ann.principal, &settings("My work"))
        .await
        .unwrap();
    let (space, _) = shared_space(&store, &ann, Vec::new()).await;
    let copy = AssembledCopy {
        seq: 3,
        document: b"a very private document".to_vec(),
        held: vec![b"a very private change".to_vec()],
    };
    store.keep_assembled(space, &copy).await.unwrap();
    let kept = store.assembled_copy(space).await.unwrap().unwrap();
    assert_eq!(kept.seq, 3);
    assert_eq!((kept.document, kept.held), (copy.document, copy.held));

    let db = Database::connect(&database.url).await.unwrap();
    for (table, columns) in [
        ("calendar_feeds", vec!["token_hash", "settings"]),
        ("assembled_documents", vec!["body"]),
    ] {
        let backend = db.get_database_backend();
        let rows = db
            .query_all_raw(sea_orm::Statement::from_string(
                backend,
                format!("SELECT * FROM {table}"),
            ))
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        for column in columns {
            let bytes: Vec<u8> = rows[0].try_get("", column).unwrap();
            for secret in [token.as_str(), "My work", "private"] {
                let is_there = bytes
                    .windows(secret.len())
                    .any(|part| part == secret.as_bytes());
                assert!(!is_there, "{table}.{column} shows {secret}");
            }
        }
    }
    db.close().await.unwrap();
    store.close().await.unwrap();
}

/// プロジェクトの文書を書く端末
struct Project<'a> {
    author: &'a Person,
    doc: SignedDocumentId,
    content: AutoCommit,
    last: Option<SignatureRecord>,
}

impl<'a> Project<'a> {
    fn new(author: &'a Person) -> Self {
        let id = ProjectId::new();
        let doc = SignedDocumentId::for_filename(&DocumentType::Project(id).filename());
        let user = author.principal.user.to_string();
        let mut content = AutoCommit::new();
        for (key, value) in [
            ("id", id.to_string().as_str()),
            ("name", "Trip"),
            ("owner_id", &user),
            ("updated_by", &user),
            ("created_at", "2026-01-01T00:00:00Z"),
            ("updated_at", "2026-01-01T00:00:00Z"),
        ] {
            content.put(ROOT, key, value).unwrap();
        }
        content.put(ROOT, "order_index", 0).unwrap();
        content.put(ROOT, "is_archived", false).unwrap();
        content.put(ROOT, "deleted", false).unwrap();
        content.commit();
        Self {
            author,
            doc,
            content,
            last: None,
        }
    }

    fn by(&mut self, author: &'a Person) {
        self.author = author;
        self.last = None;
    }

    fn rename(&mut self, name: &str) {
        let user = self.author.principal.user.to_string();
        self.content.put(ROOT, "name", name).unwrap();
        self.content.put(ROOT, "updated_by", user).unwrap();
        self.content.commit();
    }

    fn make_editor(&mut self, member: &Person) {
        let members = self.content.put_object(ROOT, "members", ObjType::Map);
        let user = member.principal.user.to_string();
        let member = self
            .content
            .put_object(members.unwrap(), user, ObjType::Map);
        let member = member.unwrap();
        let owner = self.author.principal.user.to_string();
        self.content.put(&member, "role", "editor").unwrap();
        self.content.put(&member, "deleted", false).unwrap();
        self.content.put(&member, "updated_by", owner).unwrap();
        self.content.commit();
    }

    /// `since` より後の変更を、今の書き手の署名で 1 つの荷にする
    fn item(&mut self, since: &[automerge::ChangeHash]) -> Item {
        let (hashes, changes): (Vec<_>, Vec<_>) = self
            .content
            .get_changes(since)
            .iter()
            .map(|change| (change.hash().0, change.raw_bytes().to_vec()))
            .unzip();
        let record = SignatureRecord::sign(
            &self.author.device,
            RecordKind::Changes,
            self.doc,
            self.last.as_ref(),
            hashes,
        );
        self.last = Some(record.clone());
        Item::readable(record, &changes).unwrap()
    }

    async fn space(&self, store: &Store, members: Vec<AccessMember>) -> SpaceId {
        let owner = self.author;
        let space = store
            .create_space(
                &owner.principal,
                self.doc,
                DocumentKind::Project,
                ContentMode::Readable,
            )
            .await
            .unwrap();
        let access = AccessList::sign(
            &owner.device,
            None,
            AccessListDraft {
                space,
                doc: self.doc,
                owner: owner.principal,
                members,
                content: ContentMode::Readable,
                key_epoch: None,
            },
        )
        .unwrap();
        store
            .put_access(&owner.principal, &access, None)
            .await
            .unwrap();
        space
    }
}

async fn accepted(store: &Store, person: &Person, space: SpaceId, item: &Item) {
    let outcome = push(store, person, space, item).await;
    assert!(matches!(outcome, PushOutcome::Stored(_)), "{outcome:?}");
}

fn name(contents: &Contents) -> &str {
    &contents.project.as_ref().unwrap().name
}

pub async fn a_document_continues_from_its_copy(database: &TestDatabase) {
    let store = database.store().await;
    let ann = Person::registered(&store).await;
    let mut project = Project::new(&ann);
    let space = project.space(&store, Vec::new()).await;
    accepted(&store, &ann, space, &project.item(&[])).await;

    let documents = Documents::new(store.clone());
    let first = documents.contents(space, PATIENCE).await.unwrap();
    assert_eq!(name(&first), "Trip");
    // 少しの変更では、写しを作らない
    assert!(store.assembled_copy(space).await.unwrap().is_none());

    let heads = project.content.get_heads();
    for count in 0..600 {
        project.rename(&format!("Trip {count}"));
    }
    accepted(&store, &ann, space, &project.item(&heads)).await;
    let many = documents.contents(space, PATIENCE).await.unwrap();
    assert_eq!(name(&many), "Trip 599");
    assert_eq!(store.assembled_copy(space).await.unwrap().unwrap().seq, 2);

    // 始め直したサーバは、写しから続ける
    let heads = project.content.get_heads();
    project.rename("Trip to Nara");
    accepted(&store, &ann, space, &project.item(&heads)).await;
    let documents = Documents::new(store.clone());
    let continued = documents.contents(space, PATIENCE).await.unwrap();
    assert_eq!(name(&continued), "Trip to Nara");
    // 変わっていなければ、同じものを使う
    let again = documents.contents(space, PATIENCE).await.unwrap();
    assert!(std::sync::Arc::ptr_eq(&continued, &again));
    store.close().await.unwrap();
}

pub async fn changes_wait_for_the_approval_of_their_author(database: &TestDatabase) {
    let store = database.store().await;
    let ann = Person::registered(&store).await;
    let bob = Person::registered(&store).await;
    let mut project = Project::new(&ann);
    let members = vec![bob.as_member(MemberRole::Editor)];
    let space = project.space(&store, members).await;
    accepted(&store, &ann, space, &project.item(&[])).await;
    let start = project.content.get_heads();
    let by_ann = project.last.take();
    let mut approval = project.content.fork();

    // 文書でメンバーになる前の変更は、確かめられるまで見せない
    project.by(&bob);
    project.rename("From Bob");
    accepted(&store, &bob, space, &project.item(&start)).await;
    let documents = Documents::new(store.clone());
    let before = documents.contents(space, PATIENCE).await.unwrap();
    assert_eq!(name(&before), "Trip");

    std::mem::swap(&mut project.content, &mut approval);
    project.by(&ann);
    project.last = by_ann;
    project.make_editor(&bob);
    accepted(&store, &ann, space, &project.item(&start)).await;
    let after = documents.contents(space, PATIENCE).await.unwrap();
    assert_eq!(name(&after), "From Bob");
    store.close().await.unwrap();
}

pub async fn a_document_of_another_project_is_not_read(database: &TestDatabase) {
    let store = database.store().await;
    let ann = Person::registered(&store).await;
    let mut project = Project::new(&ann);
    let space = project.space(&store, Vec::new()).await;
    // 置き場の文書とは違うプロジェクトを名乗る中身
    let other = ProjectId::new().to_string();
    project.content.put(ROOT, "id", other).unwrap();
    project.content.commit();
    assert!(project.content.get(ROOT, "id").unwrap().is_some());
    accepted(&store, &ann, space, &project.item(&[])).await;
    let read = Documents::new(store.clone())
        .contents(space, PATIENCE)
        .await;
    assert!(matches!(read, Err(DocumentError::Unreadable(_))));
    store.close().await.unwrap();
}
