//! 委ねられた鍵と、ブラウザからの書き込みの記録のテスト

use automerge::transaction::Transactable;
use automerge::{AutoCommit, Change, ROOT};
use flequit_infrastructure_automerge::signatures::{RecordKind, SignedDocumentId};
use flequit_server::store::{ConversionLimits, Joining, WebBatch, WebChange, WebPlace};
use uuid::Uuid;

use super::*;

const DIGEST: [u8; 32] = [3; 32];
const PROFILE: SignedDocumentId = SignedDocumentId([9; 16]);

/// `doc` の今の中身に続く変更
fn change(doc: &mut AutoCommit, title: &str) -> Change {
    let before = doc.get_heads();
    doc.put(ROOT, "title", title).unwrap();
    doc.commit();
    doc.get_changes(&before).remove(0)
}

fn at(space: SpaceId, change: Option<Change>) -> WebChange {
    WebChange {
        place: WebPlace::Space(space),
        change,
        members: Vec::new(),
    }
}

fn batch(changes: Vec<WebChange>) -> WebBatch {
    WebBatch {
        changes,
        ..WebBatch::default()
    }
}

pub async fn delegate(store: &Store, person: &Person) {
    let key = store.web_key(&person.principal).await.unwrap();
    let approval = KeyEntry::add(
        person.principal.user,
        KeyRole::Server,
        key.public_key,
        &person.device,
    );
    store
        .add_key_entries(&person.principal, &[approval])
        .await
        .unwrap();
}

pub async fn a_delegated_key_signs_until_it_is_revoked(database: &TestDatabase) {
    let store = database.store().await;
    let ann = Person::registered(&store).await;
    let actor = &ann.principal;
    let (space, _) = shared_space(&store, &ann, Vec::new()).await;
    let mut doc = AutoCommit::new();
    let mut write = async |title: &str| {
        let change = change(&mut doc, title);
        store
            .write_from_web(
                actor,
                PROFILE,
                Uuid::new_v4(),
                &DIGEST,
                &batch(vec![at(space, Some(change))]),
            )
            .await
    };

    assert!(matches!(write("none").await, Err(StoreError::NotDelegated)));
    let key = store.web_key(actor).await.unwrap();
    assert!(!key.is_approved);
    assert_eq!(store.web_key(actor).await.unwrap(), key);
    assert!(matches!(
        write("early").await,
        Err(StoreError::NotDelegated)
    ));
    assert!(all_items(&store, &ann, space).await.is_empty());

    delegate(&store, &ann).await;
    assert!(store.web_key(actor).await.unwrap().is_approved);
    write("one").await.unwrap();
    write("two").await.unwrap();
    let items = all_items(&store, &ann, space).await;
    let seqs: Vec<_> = items
        .iter()
        .map(|item| (item.record.key, item.record.seq))
        .collect();
    let signer = key.public_key.key_id();
    assert_eq!(seqs, [(signer, 0), (signer, 1)]);

    let last = BTreeMap::from([(DOC, 1)]);
    let revoke = KeyEntry::revoke(actor.user, signer, last, &ann.device);
    store.add_key_entries(actor, &[revoke]).await.unwrap();
    assert!(matches!(write("late").await, Err(StoreError::NotDelegated)));
    assert_eq!(all_items(&store, &ann, space).await.len(), 2);
    // もう一度委ねるときは、別の鍵になる
    let next = store.web_key(actor).await.unwrap();
    assert!(!next.is_approved && next.public_key != key.public_key);
    delegate(&store, &ann).await;
    write("again").await.unwrap();
    store.close().await.unwrap();
}

pub async fn writes_from_a_browser_go_in_once_or_not_at_all(database: &TestDatabase) {
    let store = database.store().await;
    let ann = Person::registered(&store).await;
    let bob = Person::registered(&store).await;
    let (own, _) = shared_space(&store, &bob, Vec::new()).await;
    let watched = vec![bob.as_member(MemberRole::Viewer)];
    let (theirs, _) = shared_space(&store, &ann, watched).await;
    delegate(&store, &bob).await;

    let mut doc = AutoCommit::new();
    let id = Uuid::new_v4();
    let edit = change(&mut doc, "one");
    let changes = batch(vec![at(own, Some(edit.clone())), at(theirs, None)]);
    let actor = &bob.principal;
    // 応答が届かずに、同時に何度も送り直されても 1 回だけ入る
    let send = || store.write_from_web(actor, PROFILE, id, &DIGEST, &changes);
    let answers = tokio::join!(send(), send(), send());
    let first = answers.0.unwrap();
    assert_eq!(first, [Some(hex::encode(edit.hash().0)), None]);
    assert_eq!(answers.1.unwrap(), first);
    assert_eq!(answers.2.unwrap(), first);
    assert_eq!(all_items(&store, &bob, own).await.len(), 1);
    let known = store.written_from_web(actor, id, &DIGEST).await.unwrap();
    assert_eq!(known, Some(first));
    let another = store.written_from_web(actor, id, &[4; 32]).await;
    assert!(matches!(another, Err(StoreError::Invalid(_))));
    let of_ann = store.written_from_web(&ann.principal, id, &DIGEST).await;
    assert_eq!(of_ann.unwrap(), None);

    // 書けない所が 1 つあれば、書ける所にも書かない。順番にはよらない
    let next = change(&mut doc, "two");
    let mut both = batch(vec![at(own, Some(next.clone())), at(theirs, Some(next))]);
    for _ in 0..2 {
        let id = Uuid::new_v4();
        let refused = store
            .write_from_web(actor, PROFILE, id, &DIGEST, &both)
            .await;
        assert!(matches!(refused, Err(StoreError::NotAWriter)));
        let known = store.written_from_web(actor, id, &DIGEST).await.unwrap();
        assert_eq!(known, None);
        both.changes.reverse();
    }
    assert_eq!(all_items(&store, &bob, own).await.len(), 1);
    assert!(all_items(&store, &ann, theirs).await.is_empty());
    store.close().await.unwrap();
}

pub async fn only_the_owner_adopts_and_only_the_others_leave(database: &TestDatabase) {
    let store = database.store().await;
    let ann = Person::registered(&store).await;
    let bob = Person::registered(&store).await;
    let members = vec![bob.as_member(MemberRole::Editor)];
    let (space, _) = shared_space(&store, &ann, members).await;
    for person in [&ann, &bob] {
        delegate(&store, person).await;
    }
    let first = change(&mut AutoCommit::new(), "one");
    let send = async |person: &Person, batch: WebBatch| {
        let id = Uuid::new_v4();
        let sent = store.write_from_web(&person.principal, PROFILE, id, &DIGEST, &batch);
        sent.await.map(|_| ())
    };
    send(&ann, batch(vec![at(space, Some(first.clone()))]))
        .await
        .unwrap();

    let adopting = WebBatch {
        adopted: vec![(space, vec![first.hash().0])],
        ..WebBatch::default()
    };
    let refused = send(&bob, adopting.clone()).await;
    assert!(matches!(refused, Err(StoreError::NotAllowed(_))));
    send(&ann, adopting).await.unwrap();
    let items = all_items(&store, &ann, space).await;
    let kinds: Vec<_> = items.iter().map(|item| item.record.kind).collect();
    assert_eq!(kinds, [RecordKind::Changes, RecordKind::Adopt]);

    let leaving = WebBatch {
        joining: Some((space, Joining::Leave)),
        ..WebBatch::default()
    };
    let refused = send(&ann, leaving.clone()).await;
    assert!(matches!(refused, Err(StoreError::NotAllowed(_))));
    send(&bob, leaving).await.unwrap();
    let readers = store.readers(space).await.unwrap();
    assert_eq!(readers, [ann.principal]);
    store.close().await.unwrap();
}

pub async fn delegated_keys_do_not_survive_a_change_of_mode(database: &TestDatabase) {
    let store = database.store().await;
    let ann = Person::registered(&store).await;
    store
        .set_content_target(ContentMode::Readable)
        .await
        .unwrap();
    let key = store.web_key(&ann.principal).await.unwrap();

    let db = Database::connect(&database.url).await.unwrap();
    let backend = db.get_database_backend();
    let query = Statement::from_string(backend, "SELECT secret FROM web_keys");
    let rows = db.query_all_raw(query.clone()).await.unwrap();
    let kept: Vec<u8> = rows[0].try_get("", "secret").unwrap();
    // 暗号化してある（32 バイトの鍵に、ナンスと認証タグが付く）
    assert!(kept.len() > 32);
    let as_plain = |bytes: &[u8]| SecretKey::from_bytes(&bytes.try_into().unwrap()).public_key();
    assert!(
        kept.windows(32)
            .all(|part| as_plain(part) != key.public_key)
    );

    store.set_content_target(ContentMode::Sealed).await.unwrap();
    store
        .switch_content(false, &ConversionLimits::default())
        .await
        .unwrap();
    assert!(db.query_all_raw(query).await.unwrap().is_empty());
    let refused = store.web_key(&ann.principal).await;
    assert!(matches!(refused, Err(StoreError::OtherMode)));
    store
        .set_content_target(ContentMode::Readable)
        .await
        .unwrap();
    let next = store.web_key(&ann.principal).await.unwrap();
    assert_ne!(next.public_key, key.public_key);
    db.close().await.unwrap();
    store.close().await.unwrap();
}
