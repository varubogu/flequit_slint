//! 保存量の上限のテスト

use automerge::transaction::Transactable;
use automerge::{AutoCommit, ROOT};
use flequit_infrastructure_automerge::signatures::SignedDocumentId;
use flequit_server::store::{Membership, WebBatch, WebChange, WebPlace};
use uuid::Uuid;

use super::web::delegate;
use super::*;

/// `person` が預けている量
async fn stored(store: &Store, person: &Person) -> u64 {
    // 量はアカウントから引く
    let email = format!("{}@example.com", person.principal.user);
    let account = match store.accounts_named(&email).await.unwrap()[..] {
        [account] => account,
        _ => panic!("{email} has no account"),
    };
    store.stored_bytes(account).await.unwrap()
}

/// アカウントのある人
async fn somebody(store: &Store, database: &TestDatabase) -> Person {
    let person = Person::registered(store).await;
    let email = format!("{}@example.com", person.principal.user);
    let account = store.register(&email, "hash", None).await.unwrap();
    let db = Database::connect(&database.url).await.unwrap();
    let backend = db.get_database_backend();
    let sql = match backend {
        sea_orm::DbBackend::Postgres => {
            "UPDATE login_accounts SET user_id = $1, root = $2 WHERE id = $3"
        }
        _ => "UPDATE login_accounts SET user_id = ?, root = ? WHERE id = ?",
    };
    let values = [
        person.principal.user.0.into(),
        person.principal.root.0.to_vec().into(),
        account.into(),
    ];
    db.execute_raw(Statement::from_sql_and_values(backend, sql, values))
        .await
        .unwrap();
    db.close().await.unwrap();
    person
}

pub async fn storage_ends_at_the_limit_of_the_owner(database: &TestDatabase) {
    let free = database.store().await;
    let ann = somebody(&free, database).await;
    let bob = somebody(&free, database).await;
    let editor = vec![bob.as_member(MemberRole::Editor)];
    let (space, list) = shared_space(&free, &ann, editor).await;
    let (mut hers, mut his) = (Writer::new(&ann.device), Writer::new(&bob.device));
    let first = hers.write("one");
    push(&free, &ann, space, &first).await;
    let used = stored(&free, &ann).await;
    assert!(used > 0);

    // 上限は、だれが書いても所有者の分に効く
    let store = free.clone().with_storage_limit(Some(used + 10));
    let second = his.write("two");
    let refused = PushOutcome::Rejected(RejectReason::OverLimit);
    assert_eq!(push(&store, &bob, space, &second).await, refused);
    assert_eq!(
        push(&store, &ann, space, &hers.write("three")).await,
        refused
    );
    // 前に預かったものは、送り直しても断らない
    assert_eq!(
        push(&store, &ann, space, &first).await,
        PushOutcome::AlreadyStored(1)
    );
    assert_eq!(stored(&store, &ann).await, used);
    // 自分の所有するものには、まだ書ける。上限が無ければ断らない
    let (own, _) = shared_space(&store, &bob, vec![]).await;
    let roomy = free.clone().with_storage_limit(Some(used + 10_000));
    let his_own = Writer::new(&bob.device).write("own");
    assert_eq!(
        push(&roomy, &bob, own, &his_own).await,
        PushOutcome::Stored(1)
    );
    assert!(stored(&free, &bob).await > 0);

    // 人は外せるし、退出もできる
    store
        .leave_space(&bob.principal, space, &[second])
        .await
        .unwrap();
    let without = ann.access(space, Some(&list), &ann, vec![]);
    store
        .put_access(&ann.principal, &without, None)
        .await
        .unwrap();
    assert!(stored(&store, &ann).await > used);

    // 置き場を消すと、また書ける
    store.delete_space(&ann.principal, space).await.unwrap();
    assert_eq!(stored(&store, &ann).await, 0);
    let (again, _) = shared_space(&store, &ann, vec![]).await;
    assert_eq!(
        push(&store, &ann, again, &first).await,
        PushOutcome::Stored(1)
    );
    free.close().await.unwrap();
}

/// 引き継がせただけでは、相手の分にならない
pub async fn storage_is_charged_to_owners_who_agree(database: &TestDatabase) {
    let store = database.store().await;
    let ann = somebody(&store, database).await;
    let bob = somebody(&store, database).await;
    let editor = vec![bob.as_member(MemberRole::Editor)];
    let (space, list) = shared_space(&store, &ann, editor).await;
    push(&store, &ann, space, &Writer::new(&ann.device).write("x")).await;
    let used = stored(&store, &ann).await;

    let members = vec![ann.as_member(MemberRole::Editor)];
    let handed = ann.access(space, Some(&list), &bob, members.clone());
    store
        .put_access(&ann.principal, &handed, None)
        .await
        .unwrap();
    let both = (stored(&store, &ann).await, stored(&store, &bob).await);
    assert_eq!(both, (used, 0));
    let taken = bob.access(space, Some(&handed), &bob, members);
    store
        .put_access(&bob.principal, &taken, None)
        .await
        .unwrap();
    let both = (stored(&store, &ann).await, stored(&store, &bob).await);
    assert_eq!(both, (0, used));
    let all: u64 = store
        .accounts()
        .await
        .unwrap()
        .iter()
        .map(|account| account.stored_bytes)
        .sum();
    assert_eq!(all, used);
    store.close().await.unwrap();
}

pub async fn a_browser_meets_the_same_limit(database: &TestDatabase) {
    let store = database.store().await.with_storage_limit(Some(1));
    let ann = Person::registered(&store).await;
    let bob = Person::registered(&store).await;
    let editor = vec![bob.as_member(MemberRole::Editor)];
    let (space, _) = shared_space(&store, &ann, editor).await;
    delegate(&store, &ann).await;
    let mut doc = AutoCommit::new();
    doc.put(ROOT, "title", "x").unwrap();
    doc.commit();
    let change = doc.get_changes(&[]).remove(0);
    let write = async |members: Vec<Membership>| {
        let batch = WebBatch {
            changes: vec![WebChange {
                place: WebPlace::Space(space),
                change: Some(change.clone()),
                members,
            }],
            ..WebBatch::default()
        };
        store
            .write_from_web(
                &ann.principal,
                SignedDocumentId([9; 16]),
                Uuid::new_v4(),
                &[3; 32],
                &batch,
            )
            .await
    };
    assert!(matches!(write(vec![]).await, Err(StoreError::OverLimit)));
    // 人を外すことは、いつでもできる
    let taken = Membership::Taken(bob.principal.user);
    write(vec![taken]).await.unwrap();
    assert!(store.status(&bob.principal).await.unwrap().is_empty());
    store.close().await.unwrap();
}
