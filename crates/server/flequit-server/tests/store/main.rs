//! 保存と判定のテスト。同じものを SQLite と PostgreSQL の両方で走らせる
//!
//! PostgreSQL の分は、feature `postgres` を付けて `FLEQUIT_TEST_POSTGRES_URL` を渡したときだけ走る
//! （`./scripts/test-server-postgres.sh`）。それ以外では「ignored」と表示される。

mod calendars;
#[macro_use]
mod support;
mod usage;
mod web;

use std::collections::BTreeMap;

use flequit_infrastructure_automerge::signatures::{
    KeyEntry, KeyRole, RecordKind, SecretKey, SignatureRecord,
};
use flequit_model::types::project_types::MemberRole;
use flequit_server::store::{
    MemberRequest, NewKeys, PageLimit, PushOutcome, RejectReason, StorageKey, Store, StoreError,
};
use flequit_sync::{
    AccessList, AccessListDraft, AccessMember, ContentMode, DocumentKind, Item, KeyEpoch, KeyRing,
    KeyWrap, ReceiveSecret, SpaceId,
};
use sea_orm::{ConnectionTrait, Database, Statement};

use calendars::{
    a_document_continues_from_its_copy, a_document_of_another_project_is_not_read,
    calendar_settings_are_checked_and_belong_to_one_person,
    changes_wait_for_the_approval_of_their_author, nothing_in_the_database_gives_a_calendar_away,
};
use support::{DOC, Person, TestDatabase, Writer, all_items, push, shared_space};

use usage::{
    a_browser_meets_the_same_limit, storage_ends_at_the_limit_of_the_owner,
    storage_is_charged_to_owners_who_agree,
};
use web::{
    a_delegated_key_signs_until_it_is_revoked, delegated_keys_do_not_survive_a_change_of_mode,
    only_the_owner_adopts_and_only_the_others_leave,
    writes_from_a_browser_go_in_once_or_not_at_all,
};

on_both_databases!(
    a_delegated_key_signs_until_it_is_revoked,
    writes_from_a_browser_go_in_once_or_not_at_all,
    delegated_keys_do_not_survive_a_change_of_mode,
    only_the_owner_adopts_and_only_the_others_leave,
    items_come_back_in_order_and_unchanged,
    pages_respect_their_limits,
    bodies_are_encrypted_at_rest,
    sending_again_changes_nothing,
    records_of_a_key_arrive_without_gaps,
    a_bad_item_does_not_hold_back_the_others,
    strangers_see_nothing,
    only_writers_write,
    the_owner_brings_the_records_of_former_members,
    unknown_forged_and_revoked_keys_are_refused,
    a_removed_member_loses_access,
    a_member_leaves_whatever_the_role,
    ownership_moves_with_the_access_list,
    people_ask_to_join,
    keys_are_shown_to_those_who_share,
    access_lists_are_checked_before_they_apply,
    key_entries_are_taken_together_or_not_at_all,
    a_space_is_made_once_per_owner,
    status_tells_what_is_missing,
    sealed_spaces_keep_only_the_newest_key,
    deleting_a_space_removes_everything,
    readers_never_miss_an_item_while_others_write,
    the_store_opens_only_with_its_key,
    a_restored_store_gets_a_new_identity,
    calendar_settings_are_checked_and_belong_to_one_person,
    nothing_in_the_database_gives_a_calendar_away,
    a_document_continues_from_its_copy,
    changes_wait_for_the_approval_of_their_author,
    a_document_of_another_project_is_not_read,
    storage_ends_at_the_limit_of_the_owner,
    storage_is_charged_to_owners_who_agree,
    a_browser_meets_the_same_limit,
);

async fn items_come_back_in_order_and_unchanged(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![]).await;
    let mut writer = Writer::new(&owner.device);
    let items: Vec<_> = (0..40)
        .map(|n| writer.write(&format!("task {n}")))
        .collect();

    let outcomes = store
        .push_items(&owner.principal, space, &items)
        .await
        .unwrap();
    let expected: Vec<_> = (1..=40).map(PushOutcome::Stored).collect();
    assert_eq!(outcomes, expected);
    assert_eq!(all_items(&store, &owner, space).await, items);

    // つなぎ直しても残っている
    let id = store.id();
    store.close().await.unwrap();
    let store = database.store().await;
    assert_eq!(store.id(), id);
    assert_eq!(all_items(&store, &owner, space).await, items);
    store.close().await.unwrap();
}

async fn pages_respect_their_limits(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![]).await;
    let mut writer = Writer::new(&owner.device);
    let items: Vec<_> = (0..5).map(|n| writer.write(&format!("task {n}"))).collect();
    store
        .push_items(&owner.principal, space, &items)
        .await
        .unwrap();

    for (limit, sizes) in [
        (
            PageLimit {
                items: 2,
                bytes: usize::MAX,
            },
            vec![2, 2, 1],
        ),
        // 1 つだけで上限を超えても、1 つは返して先へ進む
        (
            PageLimit {
                items: 10,
                bytes: 1,
            },
            vec![1; 5],
        ),
        (
            PageLimit {
                items: 5,
                bytes: usize::MAX,
            },
            vec![5],
        ),
    ] {
        let mut after = 0;
        let mut seen = Vec::new();
        let mut read = Vec::new();
        loop {
            let page = store
                .items_after(&owner.principal, space, after, limit)
                .await
                .unwrap();
            seen.push(page.items.len());
            after = page.items.last().unwrap().seq;
            read.extend(page.items.into_iter().map(|stored| stored.item));
            if !page.has_more {
                break;
            }
        }
        assert_eq!(seen, sizes);
        assert_eq!(read, items);
    }
    store.close().await.unwrap();
}

async fn bodies_are_encrypted_at_rest(database: &TestDatabase) {
    const TITLE: &str = "a title nobody else should read";
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![]).await;
    let mut writer = Writer::new(&owner.device);
    let items = [writer.write(TITLE), writer.write("second")];
    assert!(
        items[0]
            .body
            .bytes()
            .windows(TITLE.len())
            .any(|part| part == TITLE.as_bytes())
    );
    store
        .push_items(&owner.principal, space, &items)
        .await
        .unwrap();

    let db = Database::connect(&database.url).await.unwrap();
    let rows = db
        .query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT body FROM item_bodies ORDER BY seq",
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        let body: Vec<u8> = row.try_get("", "body").unwrap();
        assert!(
            !body
                .windows(TITLE.len())
                .any(|part| part == TITLE.as_bytes())
        );
    }

    // 別の荷の本体とすり替えると、読まずに失敗する
    db.execute_unprepared(
        "UPDATE item_bodies SET body = (SELECT body FROM item_bodies WHERE seq = 2) WHERE seq = 1",
    )
    .await
    .unwrap();
    db.close().await.unwrap();
    assert!(matches!(
        store
            .items_after(&owner.principal, space, 0, PageLimit::default())
            .await,
        Err(StoreError::Corrupt(_))
    ));
    store.close().await.unwrap();
}

async fn sending_again_changes_nothing(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![]).await;
    let mut writer = Writer::new(&owner.device);
    let items = [writer.write("one"), writer.write("two")];
    push(&store, &owner, space, &items[0]).await;

    let outcomes = store
        .push_items(&owner.principal, space, &items)
        .await
        .unwrap();
    assert_eq!(
        outcomes,
        [PushOutcome::AlreadyStored(1), PushOutcome::Stored(2)]
    );
    // 同じ鍵で枝分かれした記録
    let fork = Writer::new(&owner.device).write("another first");
    assert_eq!(
        push(&store, &owner, space, &fork).await,
        PushOutcome::Rejected(RejectReason::Conflict)
    );
    assert_eq!(all_items(&store, &owner, space).await, items);
    store.close().await.unwrap();
}

async fn records_of_a_key_arrive_without_gaps(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![]).await;
    let mut writer = Writer::new(&owner.device);
    let items: Vec<_> = (0..4).map(|n| writer.write(&format!("task {n}"))).collect();
    let out_of_order = PushOutcome::Rejected(RejectReason::OutOfOrder);

    assert_eq!(push(&store, &owner, space, &items[1]).await, out_of_order);
    let outcomes = store
        .push_items(
            &owner.principal,
            space,
            &[items[0].clone(), items[2].clone(), items[3].clone()],
        )
        .await
        .unwrap();
    assert_eq!(
        outcomes,
        [PushOutcome::Stored(1), out_of_order.clone(), out_of_order]
    );
    // 抜けた所から送り直せば続けられる
    let outcomes = store
        .push_items(&owner.principal, space, &items[1..])
        .await
        .unwrap();
    assert_eq!(outcomes, [2, 3, 4].map(PushOutcome::Stored));
    store.close().await.unwrap();
}

async fn a_bad_item_does_not_hold_back_the_others(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let editor = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![editor.as_member(MemberRole::Editor)]).await;
    let good = Writer::new(&owner.device).write("good");
    // 記録と違う変更を付けた荷
    let bad = Item {
        record: Writer::new(&editor.device).write("claimed").record,
        body: good.body.clone(),
    };
    let sealed = Item {
        record: bad.record.clone(),
        body: flequit_sync::ItemBody::Sealed {
            epoch: 1,
            bytes: vec![1, 2, 3],
        },
    };

    let outcomes = store
        .push_items(&owner.principal, space, &[bad, sealed, good.clone()])
        .await
        .unwrap();

    assert!(matches!(
        outcomes[0],
        PushOutcome::Rejected(RejectReason::Malformed(_))
    ));
    assert_eq!(
        outcomes[1..],
        [
            PushOutcome::Rejected(RejectReason::WrongMode),
            PushOutcome::Stored(1)
        ]
    );
    assert_eq!(all_items(&store, &owner, space).await, [good]);
    store.close().await.unwrap();
}

async fn strangers_see_nothing(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let (space, access) = shared_space(&store, &owner, vec![]).await;
    let item = Writer::new(&owner.device).write("private");
    push(&store, &owner, space, &item).await;

    let stranger = Person::registered(&store).await;
    // 所有者の `UserId` を名乗っても、起点が違えば別の人
    let impostor = Person::with_user(owner.principal.user);
    store
        .add_key_entries(&impostor.principal, &impostor.entries)
        .await
        .unwrap();
    for person in [&stranger, &impostor] {
        let actor = &person.principal;
        assert!(store.status(actor).await.unwrap().is_empty());
        assert!(matches!(
            store
                .items_after(actor, space, 0, PageLimit::default())
                .await,
            Err(StoreError::NotFound)
        ));
        assert!(matches!(
            store.access_lists(actor, space, 0).await,
            Err(StoreError::NotFound)
        ));
        // 正しく署名された他人の荷でも、読めない人からは受け取らない
        assert!(matches!(
            store
                .push_items(actor, space, std::slice::from_ref(&item))
                .await,
            Err(StoreError::NotFound)
        ));
        let takeover = person.access(space, Some(&access), person, vec![]);
        assert!(matches!(
            store.put_access(actor, &takeover, None).await,
            Err(StoreError::NotFound)
        ));
        assert!(matches!(
            store.delete_space(actor, space).await,
            Err(StoreError::NotFound)
        ));
    }
    store.close().await.unwrap();
}

async fn only_writers_write(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let editor = Person::registered(&store).await;
    let viewer = Person::registered(&store).await;
    let (space, access) = shared_space(
        &store,
        &owner,
        vec![
            editor.as_member(MemberRole::Editor),
            viewer.as_member(MemberRole::Viewer),
        ],
    )
    .await;
    let by_editor = Writer::new(&editor.device).write("by the editor");
    let by_viewer = Writer::new(&viewer.device).write("by the viewer");
    let refused = PushOutcome::Rejected(RejectReason::NotAWriter);

    assert_eq!(
        push(&store, &editor, space, &by_editor).await,
        PushOutcome::Stored(1)
    );
    assert_eq!(push(&store, &viewer, space, &by_viewer).await, refused);
    // 書ける人に取り次いでもらっても同じ
    assert_eq!(push(&store, &editor, space, &by_viewer).await, refused);
    // 読むことはできる
    assert_eq!(
        all_items(&store, &viewer, space).await,
        std::slice::from_ref(&by_editor)
    );

    // 役割が変われば、同じ荷をそのまま送れる
    let promoted = owner.access(
        space,
        Some(&access),
        &owner,
        vec![viewer.as_member(MemberRole::Editor)],
    );
    store
        .put_access(&owner.principal, &promoted, None)
        .await
        .unwrap();
    assert_eq!(
        push(&store, &viewer, space, &by_viewer).await,
        PushOutcome::Stored(2)
    );
    store.close().await.unwrap();
}

async fn the_owner_brings_the_records_of_former_members(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let editor = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![editor.as_member(MemberRole::Editor)]).await;
    // 載せる前に外れた人。サーバには登録していないが、鍵の一覧は所有者が届けられる
    let former = Person::new();
    let item = Writer::new(&former.device).write("written long ago");

    assert_eq!(
        push(&store, &owner, space, &item).await,
        PushOutcome::Rejected(RejectReason::UnknownKey)
    );
    store
        .add_key_entries(&former.principal, &former.entries)
        .await
        .unwrap();
    assert_eq!(
        push(&store, &editor, space, &item).await,
        PushOutcome::Rejected(RejectReason::NotAWriter)
    );
    assert_eq!(
        push(&store, &owner, space, &item).await,
        PushOutcome::Stored(1)
    );
    store.close().await.unwrap();
}

async fn unknown_forged_and_revoked_keys_are_refused(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![]).await;
    let unknown = SecretKey::generate();
    assert_eq!(
        push(&store, &owner, space, &Writer::new(&unknown).write("?")).await,
        PushOutcome::Rejected(RejectReason::UnknownKey)
    );
    let mut forged = Writer::new(&owner.device).write("forged");
    forged.record.sig[0] ^= 1;
    assert_eq!(
        push(&store, &owner, space, &forged).await,
        PushOutcome::Rejected(RejectReason::BadSignature)
    );
    // 復旧鍵は変更に署名できない
    assert_eq!(
        push(
            &store,
            &owner,
            space,
            &Writer::new(&owner.recovery).write("x")
        )
        .await,
        PushOutcome::Rejected(RejectReason::BadSignature)
    );

    // 2 台目の端末鍵を、連番 0 までで失効させる
    let second = SecretKey::generate();
    let user = owner.principal.user;
    let mut writer = Writer::new(&second);
    let items = [writer.write("before"), writer.write("after")];
    let cutoff = BTreeMap::from([(DOC, 0)]);
    store
        .add_key_entries(
            &owner.principal,
            &[
                KeyEntry::add(user, KeyRole::Device, second.public_key(), &owner.device),
                KeyEntry::revoke(user, second.key_id(), cutoff, &owner.device),
            ],
        )
        .await
        .unwrap();
    let outcomes = store
        .push_items(&owner.principal, space, &items)
        .await
        .unwrap();
    assert_eq!(
        outcomes,
        [
            PushOutcome::Stored(1),
            PushOutcome::Rejected(RejectReason::BadSignature)
        ]
    );
    store.close().await.unwrap();
}

async fn a_removed_member_loses_access(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let editor = Person::registered(&store).await;
    let (space, access) =
        shared_space(&store, &owner, vec![editor.as_member(MemberRole::Editor)]).await;
    let mut writer = Writer::new(&editor.device);
    push(&store, &editor, space, &writer.write("before")).await;

    let without = owner.access(space, Some(&access), &owner, vec![]);
    store
        .put_access(&owner.principal, &without, None)
        .await
        .unwrap();

    let actor = &editor.principal;
    assert!(store.status(actor).await.unwrap().is_empty());
    assert!(matches!(
        store
            .items_after(actor, space, 0, PageLimit::default())
            .await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store
            .push_items(actor, space, &[writer.write("after")])
            .await,
        Err(StoreError::NotFound)
    ));
    // 外れる前の荷は残る
    assert_eq!(all_items(&store, &owner, space).await.len(), 1);
    store.close().await.unwrap();
}

async fn a_member_leaves_whatever_the_role(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let viewer = Person::registered(&store).await;
    let member = vec![viewer.as_member(MemberRole::Viewer)];
    let (space, access) = shared_space(&store, &owner, member.clone()).await;
    let mut writer = Writer::new(&viewer.device);
    let items = [writer.write("first record"), writer.write("I am leaving")];

    let by_owner = Writer::new(&owner.device).write("not the member's");
    for wrong in [&[][..], &[by_owner][..], &items[1..]] {
        assert!(matches!(
            store.leave_space(&viewer.principal, space, wrong).await,
            Err(StoreError::Invalid(_))
        ));
    }
    assert!(all_items(&store, &viewer, space).await.is_empty());

    store
        .leave_space(&viewer.principal, space, &items)
        .await
        .unwrap();
    assert_eq!(all_items(&store, &owner, space).await, items);
    assert!(store.status(&viewer.principal).await.unwrap().is_empty());
    assert!(matches!(
        store
            .push_items(&viewer.principal, space, &[writer.write("too late")])
            .await,
        Err(StoreError::NotFound)
    ));

    // 退出に気付いていない一覧では戻れない。1 度外してからなら招き直せる
    let unaware = owner.access(space, Some(&access), &owner, member.clone());
    assert!(matches!(
        store.put_access(&owner.principal, &unaware, None).await,
        Err(StoreError::StaleAccess)
    ));
    let without = owner.access(space, Some(&access), &owner, vec![]);
    store
        .put_access(&owner.principal, &without, None)
        .await
        .unwrap();
    let again = owner.access(space, Some(&without), &owner, member);
    store
        .put_access(&owner.principal, &again, None)
        .await
        .unwrap();
    assert_eq!(all_items(&store, &viewer, space).await.len(), 2);

    // 所有者は、引き継がずには抜けられない
    let last = Writer::new(&owner.device).write("bye");
    assert!(matches!(
        store.leave_space(&owner.principal, space, &[last]).await,
        Err(StoreError::NotAllowed(_))
    ));
    store.close().await.unwrap();
}

async fn people_ask_to_join(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let guest = Person::registered(&store).await;
    let other = Person::registered(&store).await;
    let (space, access) = shared_space(&store, &owner, vec![]).await;

    let nowhere = SpaceId(uuid::Uuid::new_v4());
    assert!(matches!(
        store
            .request_membership(&guest.principal, nowhere, "Guest")
            .await,
        Err(StoreError::NotFound)
    ));
    for (person, name) in [(&guest, "Gues"), (&other, "Other"), (&guest, "Guest")] {
        store
            .request_membership(&person.principal, space, name)
            .await
            .unwrap();
    }
    // すでに読める人の依頼は残らない
    store
        .request_membership(&owner.principal, space, "Owner")
        .await
        .unwrap();
    let names = |requests: Vec<MemberRequest>| {
        let mut names: Vec<_> = requests.into_iter().map(|r| r.display_name).collect();
        names.sort();
        names
    };
    let seen = store.member_requests(&owner.principal, space).await;
    assert_eq!(names(seen.unwrap()), ["Guest", "Other"]);
    let spaces = store.status(&owner.principal).await.unwrap();
    assert_eq!(spaces[0].member_requests, 2);
    let seen = store.member_requests(&guest.principal, space).await;
    assert_eq!(names(seen.unwrap()), ["Guest"], "only their own");

    // 頼んだだけでは読めない
    assert!(store.status(&guest.principal).await.unwrap().is_empty());
    assert!(matches!(
        store
            .items_after(&guest.principal, space, 0, PageLimit::default())
            .await,
        Err(StoreError::NotFound)
    ));

    // 断れるのは所有者、取り下げられるのは本人だけ
    assert!(matches!(
        store
            .remove_member_request(&other.principal, space, &guest.principal)
            .await,
        Err(StoreError::NotFound)
    ));
    store
        .remove_member_request(&other.principal, space, &other.principal)
        .await
        .unwrap();
    // 一覧に載せると、依頼は片付く
    let members = vec![guest.as_member(MemberRole::Viewer)];
    let list = owner.access(space, Some(&access), &owner, members);
    store
        .put_access(&owner.principal, &list, None)
        .await
        .unwrap();
    let seen = store.member_requests(&owner.principal, space).await;
    assert!(seen.unwrap().is_empty());
    store.close().await.unwrap();
}

async fn keys_are_shown_to_those_who_share(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let guest = Person::registered(&store).await;
    let member = Person::registered(&store).await;
    let members = vec![member.as_member(MemberRole::Editor)];
    let (space, _) = shared_space(&store, &owner, members).await;
    let sees = async |viewer: &Person, person: &Person| {
        let seen = store
            .key_entries_seen_by(&viewer.principal, &person.principal)
            .await;
        match seen {
            Ok(entries) => {
                assert_eq!(entries, person.entries);
                true
            }
            Err(StoreError::NotFound) => false,
            Err(error) => panic!("{error}"),
        }
    };
    assert!(sees(&owner, &member).await && sees(&member, &owner).await);
    assert!(!sees(&owner, &guest).await && !sees(&guest, &owner).await);

    // 頼んだ人と頼まれた所有者は、互いの指紋を確かめられる。ほかのメンバーとはまだ関わりがない
    store
        .request_membership(&guest.principal, space, "Guest")
        .await
        .unwrap();
    assert!(sees(&owner, &guest).await && sees(&guest, &owner).await);
    assert!(!sees(&member, &guest).await && !sees(&guest, &member).await);
    store.close().await.unwrap();
}

async fn ownership_moves_with_the_access_list(database: &TestDatabase) {
    let store = database.store().await;
    let first = Person::registered(&store).await;
    let second = Person::registered(&store).await;
    let (space, access) =
        shared_space(&store, &first, vec![second.as_member(MemberRole::Editor)]).await;
    // メンバーが自分を所有者にすることはできない
    let grab = second.access(space, Some(&access), &second, vec![]);
    assert!(matches!(
        store.put_access(&second.principal, &grab, None).await,
        Err(StoreError::NotAllowed(_))
    ));

    let members = vec![first.as_member(MemberRole::Editor)];
    let handed = first.access(space, Some(&access), &second, members);
    store
        .put_access(&first.principal, &handed, None)
        .await
        .unwrap();

    let back = first.access(space, Some(&handed), &first, vec![]);
    assert!(matches!(
        store.put_access(&first.principal, &back, None).await,
        Err(StoreError::NotAllowed(_))
    ));
    assert!(matches!(
        store.delete_space(&first.principal, space).await,
        Err(StoreError::NotAllowed(_))
    ));
    let next = second.access(space, Some(&handed), &second, vec![]);
    store
        .put_access(&second.principal, &next, None)
        .await
        .unwrap();
    assert_eq!(
        store
            .access_lists(&second.principal, space, 1)
            .await
            .unwrap(),
        [handed, next]
    );
    store.close().await.unwrap();
}

async fn access_lists_are_checked_before_they_apply(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let other = Person::registered(&store).await;
    let space = store
        .create_space(
            &owner.principal,
            DOC,
            DocumentKind::Project,
            ContentMode::Readable,
        )
        .await
        .unwrap();
    let actor = &owner.principal;
    // 一覧が届くまでは、作った人も読めない
    assert!(store.status(actor).await.unwrap().is_empty());

    let first = owner.access(space, None, &owner, vec![]);
    let mut draft = first.access.clone();
    let by_recovery = AccessList::sign(&owner.recovery, None, draft.clone()).unwrap();
    let by_other = AccessList::sign(&other.device, None, draft.clone()).unwrap();
    let mut tampered = first.clone();
    tampered
        .access
        .members
        .push(other.as_member(MemberRole::Editor));
    draft.content = ContentMode::Sealed;
    draft.key_epoch = Some(KeyEpoch {
        epoch: 1,
        commitment: [0; 32],
    });
    let sealed = AccessList::sign(&owner.device, None, draft).unwrap();
    let for_other = owner.access(space, None, &other, vec![]);
    for wrong in [by_recovery, by_other, tampered, sealed, for_other] {
        assert!(matches!(
            store.put_access(actor, &wrong, None).await,
            Err(StoreError::Invalid(_))
        ));
    }

    store.put_access(actor, &first, None).await.unwrap();
    // 返事が届かずに送り直しても成功する
    store.put_access(actor, &first, None).await.unwrap();
    let second = owner.access(space, Some(&first), &owner, vec![]);
    store.put_access(actor, &second, None).await.unwrap();
    // もう 1 台の端末が、古い一覧の続きを送ってきた
    let late = owner.access(
        space,
        Some(&first),
        &owner,
        vec![other.as_member(MemberRole::Editor)],
    );
    for stale in [&late, &first] {
        assert!(matches!(
            store.put_access(actor, stale, None).await,
            Err(StoreError::StaleAccess)
        ));
    }
    assert_eq!(
        store.access_lists(actor, space, 0).await.unwrap(),
        [first, second]
    );
    store.close().await.unwrap();
}

async fn key_entries_are_taken_together_or_not_at_all(database: &TestDatabase) {
    let store = database.store().await;
    let person = Person::new();
    let other = Person::new();
    let user = person.principal.user;
    let actor = &person.principal;

    // 起点が無い
    assert!(matches!(
        store.add_key_entries(actor, &person.entries[1..]).await,
        Err(StoreError::Invalid(_))
    ));
    assert!(store.key_entries(actor).await.unwrap().is_empty());
    assert_eq!(
        store.add_key_entries(actor, &person.entries).await.unwrap(),
        2
    );
    assert_eq!(
        store.add_key_entries(actor, &person.entries).await.unwrap(),
        0
    );

    let device = SecretKey::generate();
    let good = KeyEntry::add(user, KeyRole::Device, device.public_key(), &person.device);
    let by_stranger = KeyEntry::add(user, KeyRole::Device, device.public_key(), &other.device);
    let second_root = KeyEntry::add(
        user,
        KeyRole::Recovery,
        SecretKey::generate().public_key(),
        &person.device,
    );
    let mut forged = good.clone();
    forged.sig[0] ^= 1;
    // サーバへ委ねた鍵は、端末を増やすことも外すこともできない
    let web = SecretKey::generate();
    let web_key = KeyEntry::add(user, KeyRole::Server, web.public_key(), &person.device);
    store
        .add_key_entries(actor, std::slice::from_ref(&web_key))
        .await
        .unwrap();
    let mut kept = person.entries.clone();
    kept.push(web_key);
    let sneaked_in = SecretKey::generate().public_key();
    let add_by_web = KeyEntry::add(user, KeyRole::Device, sneaked_in, &web);
    let owner_key = person.device.key_id();
    let revoke_by_web = KeyEntry::revoke(user, owner_key, BTreeMap::new(), &web);
    for bad in [
        by_stranger,
        second_root,
        forged,
        other.entries[0].clone(),
        add_by_web,
        revoke_by_web,
    ] {
        assert!(matches!(
            store.add_key_entries(actor, &[good.clone(), bad]).await,
            Err(StoreError::Invalid(_))
        ));
        assert_eq!(store.key_entries(actor).await.unwrap(), kept);
    }
    assert_eq!(
        store
            .add_key_entries(actor, std::slice::from_ref(&good))
            .await
            .unwrap(),
        1
    );
    kept.push(good);
    assert_eq!(store.key_entries(actor).await.unwrap(), kept);
    store.close().await.unwrap();
}

async fn a_space_is_made_once_per_owner(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let squatter = Person::registered(&store).await;
    let create = async |person: &Person| {
        store
            .create_space(
                &person.principal,
                DOC,
                DocumentKind::Project,
                ContentMode::Readable,
            )
            .await
            .unwrap()
    };
    // 同じ文書の ID で先に作られていても、別の置き場になる
    let theirs = create(&squatter).await;

    let attempts: Vec<_> = (0..8)
        .map(|_| {
            let (store, actor) = (store.clone(), owner.principal);
            tokio::spawn(async move {
                store
                    .create_space(&actor, DOC, DocumentKind::Project, ContentMode::Readable)
                    .await
                    .unwrap()
            })
        })
        .collect();
    let space = create(&owner).await;
    assert_ne!(space, theirs);
    for attempt in attempts {
        assert_eq!(attempt.await.unwrap(), space);
    }
    let access = owner.access(space, None, &owner, vec![]);
    store
        .put_access(&owner.principal, &access, None)
        .await
        .unwrap();
    assert_eq!(create(&owner).await, space);

    // 引き継いだ後は自分のものではないので、新しく作れる
    let handed = owner.access(space, Some(&access), &squatter, vec![]);
    store
        .put_access(&owner.principal, &handed, None)
        .await
        .unwrap();
    assert_ne!(create(&owner).await, space);

    let unregistered = Person::new();
    assert!(matches!(
        store
            .create_space(
                &unregistered.principal,
                DOC,
                DocumentKind::Project,
                ContentMode::Readable
            )
            .await,
        Err(StoreError::NotAllowed(_))
    ));
    store.close().await.unwrap();
}

async fn status_tells_what_is_missing(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let editor = Person::registered(&store).await;
    let (space, access) =
        shared_space(&store, &owner, vec![editor.as_member(MemberRole::Editor)]).await;
    let next = owner.access(space, Some(&access), &owner, access.access.members.clone());
    store
        .put_access(&owner.principal, &next, None)
        .await
        .unwrap();
    let mut by_owner = Writer::new(&owner.device);
    let mut by_editor = Writer::new(&editor.device);
    for item in [
        by_owner.write("a"),
        by_editor.write("b"),
        by_owner.write("c"),
    ] {
        push(&store, &owner, space, &item).await;
    }

    let status = store.status(&editor.principal).await.unwrap();

    assert_eq!(status.len(), 1);
    let status = &status[0];
    assert_eq!((status.space, status.doc), (space, DOC));
    assert_eq!(status.kind, DocumentKind::Project);
    assert_eq!(status.mode, ContentMode::Readable);
    assert_eq!((status.last_seq, status.access_seq), (3, 1));
    assert_eq!(
        status.record_seqs,
        BTreeMap::from([(owner.device.key_id(), 1), (editor.device.key_id(), 0)])
    );
    store.close().await.unwrap();
}

/// `owner` が持つ鍵 `ring` の世代を書いた一覧
fn sealed_access(
    owner: &Person,
    previous: Option<&AccessList>,
    ring: &KeyRing,
    space: SpaceId,
    members: Vec<AccessMember>,
) -> AccessList {
    AccessList::sign(
        &owner.device,
        previous,
        AccessListDraft {
            space,
            doc: DOC,
            owner: owner.principal,
            members,
            content: ContentMode::Sealed,
            key_epoch: Some(ring.epoch()),
        },
    )
    .unwrap()
}

/// 受け取り鍵を公開した人
async fn receiver(store: &Store) -> (Person, ReceiveSecret) {
    let mut person = Person::new();
    let secret = ReceiveSecret::generate();
    person.entries.push(KeyEntry::receive(
        person.principal.user,
        secret.public_key(),
        &person.device,
    ));
    store
        .add_key_entries(&person.principal, &person.entries)
        .await
        .unwrap();
    (person, secret)
}

fn wraps(ring: &KeyRing, secrets: &[&ReceiveSecret]) -> Vec<KeyWrap> {
    secrets
        .iter()
        .map(|secret| ring.wrap_for(&secret.public_key()).unwrap())
        .collect()
}

async fn are_keys_due(store: &Store, person: &Person) -> bool {
    store.status(&person.principal).await.unwrap()[0].are_keys_due
}

async fn sealed_spaces_keep_only_the_newest_key(database: &TestDatabase) {
    let store = database.store().await;
    let (owner, phone) = receiver(&store).await;
    let (guest, tablet) = receiver(&store).await;
    let actor = &owner.principal;
    let space = store
        .create_space(actor, DOC, DocumentKind::Project, ContentMode::Sealed)
        .await
        .unwrap();
    let first = KeyRing::create(space);
    let list = sealed_access(&owner, None, &first, space, vec![]);
    let keys = |ring: &KeyRing, previous, secrets: &[&ReceiveSecret]| NewKeys {
        previous,
        wraps: wraps(ring, secrets),
    };
    // 鍵と一覧は一緒でなければ始まらない。読めない端末あての包みは預からない
    for wrong in [
        None,
        Some(NewKeys::default()),
        Some(keys(&first, None, &[&phone, &tablet])),
    ] {
        assert!(matches!(
            store.put_access(actor, &list, wrong.as_ref()).await,
            Err(StoreError::Invalid(_))
        ));
    }
    store
        .put_access(actor, &list, Some(&keys(&first, None, &[&phone])))
        .await
        .unwrap();
    assert!(!are_keys_due(&store, &owner).await);
    let mut writer = Writer::new(&owner.device);
    let early = first.seal(writer.write("early"));
    assert_eq!(
        push(&store, &owner, space, &early).await,
        PushOutcome::Stored(1)
    );
    let plain = writer.write("plain");
    assert_eq!(
        push(&store, &owner, space, &plain).await,
        PushOutcome::Rejected(RejectReason::WrongMode)
    );

    // 人を足しても鍵は同じ。新しい人の端末あての包みが足りないことを、両方に知らせる
    let members = vec![guest.as_member(MemberRole::Editor)];
    let shared = sealed_access(&owner, Some(&list), &first, space, members);
    store.put_access(actor, &shared, None).await.unwrap();
    assert!(are_keys_due(&store, &owner).await);
    assert!(are_keys_due(&store, &guest).await);
    let for_owner = store
        .add_key_wraps(&guest.principal, space, 1, &wraps(&first, &[&phone]))
        .await;
    assert!(matches!(for_owner, Err(StoreError::Invalid(_))));
    store
        .add_key_wraps(actor, space, 1, &wraps(&first, &[&tablet]))
        .await
        .unwrap();
    assert!(!are_keys_due(&store, &owner).await);
    assert!(!are_keys_due(&store, &guest).await);

    // 人を外すと、その端末あての包みが残っていることを知らせる
    let removed = sealed_access(&owner, Some(&shared), &first, space, vec![]);
    store.put_access(actor, &removed, None).await.unwrap();
    assert!(are_keys_due(&store, &owner).await);
    let (second, previous) = first.next();
    let renewed = sealed_access(&owner, Some(&removed), &second, space, vec![]);
    for wrong in [
        None,
        Some(keys(&second, None, &[&phone])),
        Some(keys(&second, Some(previous.clone()), &[&phone, &tablet])),
    ] {
        assert!(matches!(
            store.put_access(actor, &renewed, wrong.as_ref()).await,
            Err(StoreError::Invalid(_))
        ));
    }
    store
        .put_access(
            actor,
            &renewed,
            Some(&keys(&second, Some(previous), &[&phone])),
        )
        .await
        .unwrap();
    assert!(!are_keys_due(&store, &owner).await);

    // 古い鍵で封じた荷と、古い鍵の包みは受け取らない
    assert_eq!(
        push(&store, &owner, space, &first.seal(plain.clone())).await,
        PushOutcome::Rejected(RejectReason::OldKey)
    );
    assert!(matches!(
        store
            .add_key_wraps(actor, space, 1, &wraps(&first, &[&phone]))
            .await,
        Err(StoreError::OldKey)
    ));
    let late = second.seal(plain);
    assert_eq!(
        push(&store, &owner, space, &late).await,
        PushOutcome::Stored(2)
    );
    let kept = store.space_keys(actor, space).await.unwrap();
    assert_eq!((kept.epoch, kept.wraps.len()), (2, 1));
    let ring = KeyRing::open(space, &second.epoch(), &kept.wraps, &kept.previous, &phone).unwrap();
    let items = all_items(&store, &owner, space).await;
    assert_eq!(items, [early, late]);
    for item in items {
        ring.unseal(item).unwrap().check_readable().unwrap();
    }
    assert!(matches!(
        store.space_keys(&guest.principal, space).await,
        Err(StoreError::NotFound)
    ));

    // 失効した端末は、宛先でなくなる
    let revocation = KeyEntry::revoke(
        owner.principal.user,
        owner.device.key_id(),
        BTreeMap::new(),
        &owner.recovery,
    );
    store.add_key_entries(actor, &[revocation]).await.unwrap();
    assert!(are_keys_due(&store, &owner).await);
    store.close().await.unwrap();
}

async fn deleting_a_space_removes_everything(database: &TestDatabase) {
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let editor = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![editor.as_member(MemberRole::Editor)]).await;
    push(
        &store,
        &owner,
        space,
        &Writer::new(&owner.device).write("x"),
    )
    .await;

    assert!(matches!(
        store.delete_space(&editor.principal, space).await,
        Err(StoreError::NotAllowed(_))
    ));
    store.delete_space(&owner.principal, space).await.unwrap();

    assert!(store.status(&owner.principal).await.unwrap().is_empty());
    let db = Database::connect(&database.url).await.unwrap();
    for table in [
        "spaces",
        "access_lists",
        "space_members",
        "items",
        "item_bodies",
    ] {
        let row = db
            .query_one_raw(Statement::from_string(
                db.get_database_backend(),
                format!("SELECT COUNT(*) AS n FROM {table}"),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<i64>("", "n").unwrap(), 0, "{table}");
    }
    db.close().await.unwrap();
    store.close().await.unwrap();
}

/// 通し番号の順に読み進める端末が、同時に書かれた荷を読み飛ばさない。サーバが 2 台でも同じ
async fn readers_never_miss_an_item_while_others_write(database: &TestDatabase) {
    const WRITERS: usize = 6;
    const ITEMS: usize = 12;
    let servers = [database.store().await, database.store().await];
    let owner = Person::registered(&servers[0]).await;
    let mut people = Vec::new();
    for _ in 0..WRITERS {
        people.push(Person::registered(&servers[0]).await);
    }
    let members = people
        .iter()
        .map(|person| person.as_member(MemberRole::Editor))
        .collect();
    let (space, _) = shared_space(&servers[0], &owner, members).await;

    let writing: Vec<_> = people
        .into_iter()
        .enumerate()
        .map(|(index, person)| {
            let store = servers[index % 2].clone();
            tokio::spawn(async move {
                let mut writer = Writer::new(&person.device);
                for n in 0..ITEMS {
                    let item = writer.write(&format!("{index}-{n}"));
                    let outcome = push(&store, &person, space, &item).await;
                    assert!(matches!(outcome, PushOutcome::Stored(_)), "{outcome:?}");
                }
            })
        })
        .collect();
    let mut seen = Vec::new();
    while seen.len() < WRITERS * ITEMS {
        assert!(
            seen.len() == seen.last().map_or(0, |last| *last as usize),
            "a gap in {seen:?}"
        );
        // 読んだ後に確かめると、その間に書かれた最後の荷を読まずに終わることがある
        let is_done = writing.iter().all(|task| task.is_finished());
        let after = seen.last().copied().unwrap_or(0);
        let page = servers[1]
            .items_after(&owner.principal, space, after, PageLimit::default())
            .await
            .unwrap();
        seen.extend(page.items.iter().map(|item| item.seq));
        if page.items.is_empty() && is_done {
            break;
        }
        tokio::task::yield_now().await;
    }
    for task in writing {
        task.await.unwrap();
    }
    assert_eq!(seen, (1..=(WRITERS * ITEMS) as u64).collect::<Vec<_>>());
    for store in servers {
        store.close().await.unwrap();
    }
}

async fn the_store_opens_only_with_its_key(database: &TestDatabase) {
    database.store().await.close().await.unwrap();
    assert!(matches!(
        database.store_with(StorageKey::from_bytes(&[2; 32])).await,
        Err(StoreError::Configuration(_))
    ));
    database.store().await.close().await.unwrap();
}

async fn a_restored_store_gets_a_new_identity(database: &TestDatabase) {
    let mut store = database.store().await;
    let before = store.id();
    let owner = Person::registered(&store).await;
    let token_key = store.token_key().await.unwrap().key_id();
    let web_key = store.web_key(&owner.principal).await.unwrap();

    let after = store.renew_id().await.unwrap();
    store.close().await.unwrap();

    assert_ne!(after, before);
    let store = database.store().await;
    assert_eq!(store.id(), after);
    assert_eq!(
        store.key_entries(&owner.principal).await.unwrap(),
        owner.entries
    );
    assert_eq!(store.token_key().await.unwrap().key_id(), token_key);
    // 戻す前に署名した連番を、違う変更に使わないよう取り替える
    assert_ne!(store.web_key(&owner.principal).await.unwrap(), web_key);
    store.close().await.unwrap();
}

/// 複数台で動かすのは PostgreSQL だけなので、同時の初回起動もそこでだけ確かめる
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    not(feature = "postgres"),
    ignore = "needs a PostgreSQL server: ./scripts/test-server-postgres.sh"
)]
async fn servers_can_start_together_on_an_empty_database() {
    let database = TestDatabase::postgres().await;
    let (a, b, c) = tokio::join!(database.store(), database.store(), database.store());
    assert_eq!([a.id(), b.id()], [c.id(); 2]);
    let (key_a, key_b) = tokio::join!(a.token_key(), b.token_key());
    assert_eq!(key_a.unwrap().key_id(), key_b.unwrap().key_id());
    for store in [a, b, c] {
        store.close().await.unwrap();
    }
    database.remove().await;
}

/// 引き受けの記録も、変更の記録と同じ鎖に続けて預かれる
#[tokio::test]
async fn an_adopting_record_is_stored() {
    let database = TestDatabase::sqlite().await;
    let store = database.store().await;
    let owner = Person::registered(&store).await;
    let (space, _) = shared_space(&store, &owner, vec![]).await;
    let made = Writer::new(&owner.device).write("before signatures");
    let changes = flequit_sync::decode_changes(made.body.bytes()).unwrap();
    let record = SignatureRecord::sign(
        &owner.device,
        RecordKind::Adopt,
        DOC,
        None,
        made.record.hashes.clone(),
    );
    let item = Item::readable(record, &changes).unwrap();
    assert_eq!(
        push(&store, &owner, space, &item).await,
        PushOutcome::Stored(1)
    );
    store.close().await.unwrap();
    database.remove().await;
}
