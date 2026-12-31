//! 中身の方式の変更のテスト。どちらの向きも、SQLite と PostgreSQL の両方で走らせる
//!
//! `server-content-modes.md`「確かめること」のうち、サーバの分。端末を含む分は `flequit-sync-tests`。

#[macro_use]
#[path = "../store/support.rs"]
#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use flequit_infrastructure_automerge::signatures::KeyEntry;
use flequit_model::types::project_types::MemberRole;
use flequit_server::store::{
    ConversionLimits, NewKeys, PushOutcome, RejectReason, Store, StoreError, WaitingReason,
};
use flequit_sync::api::{
    ChangeNeed, ConversionKey, NewKeys as WireNewKeys, Preparation, WireKeyWrap, WirePreviousKey,
};
use flequit_sync::{
    AccessList, AccessListDraft, AccessMember, ChangeReport, ContentMode, DocumentKind, Item,
    KeyRing, KeyWrap, ReceiveSecret, SpaceId,
};
use sea_orm::{ConnectionTrait, Database};
use uuid::Uuid;

use support::{DOC, Person, TestDatabase, Writer, all_items, push};

on_both_databases!(
    content_is_the_same_after_the_switch,
    nothing_is_lost_while_devices_write,
    a_conversion_survives_being_killed,
    damage_is_found_before_the_switch,
    damaged_sources_are_told_apart,
    items_are_checked_in_parts,
    a_change_of_people_starts_over,
    a_new_device_starts_over,
    unfinished_spaces_follow_later,
    going_back_drops_the_copies,
    only_the_owner_prepares_and_only_readers_confirm,
    conversion_waits_for_disk_space_and_the_operator,
    old_copies_are_kept_for_a_while,
    an_empty_server_changes_at_once,
);

const BOTH: [ContentMode; 2] = [ContentMode::Readable, ContentMode::Sealed];

fn fast() -> ConversionLimits {
    ConversionLimits {
        batch_items: 3,
        bytes_per_second: u64::MAX,
        spare_bytes: 0,
        ..ConversionLimits::default()
    }
}

fn other(mode: ContentMode) -> ContentMode {
    match mode {
        ContentMode::Readable => ContentMode::Sealed,
        ContentMode::Sealed => ContentMode::Readable,
    }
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

/// 所有者から見た置き場
#[derive(Clone)]
struct Space {
    id: SpaceId,
    list: AccessList,
    ring: Option<KeyRing>,
}

impl Space {
    async fn create(
        store: &Store,
        owner: &Person,
        mode: ContentMode,
        members: Vec<AccessMember>,
        secrets: &[&ReceiveSecret],
    ) -> Self {
        let id = store
            .create_space(&owner.principal, DOC, DocumentKind::Project, mode)
            .await
            .unwrap();
        let ring = (mode == ContentMode::Sealed).then(|| KeyRing::create(id));
        let draft = AccessListDraft {
            space: id,
            doc: DOC,
            owner: owner.principal,
            members,
            content: mode,
            key_epoch: ring.as_ref().map(KeyRing::epoch),
        };
        let list = AccessList::sign(&owner.device, None, draft).unwrap();
        let keys = ring.as_ref().map(|ring| NewKeys {
            previous: None,
            wraps: wraps(ring, secrets),
        });
        store
            .put_access(&owner.principal, &list, keys.as_ref())
            .await
            .unwrap();
        Self { id, list, ring }
    }

    fn seal(&self, item: Item) -> Item {
        match &self.ring {
            Some(ring) => ring.seal(item),
            None => item,
        }
    }

    fn unseal(&self, item: Item) -> Item {
        match &self.ring {
            Some(ring) => ring.unseal(item).unwrap(),
            None => item,
        }
    }

    /// 所有者の端末がする準備と、切り替えた後の置き場
    async fn preparation(
        &self,
        store: &Store,
        owner: &Person,
        secrets: &[&ReceiveSecret],
    ) -> (Preparation, Self) {
        let info = store.mode_change(&owner.principal, self.id).await.unwrap();
        let mut draft = self.list.access.clone();
        draft.content = info.target;
        let (ring, keys, for_server) = match &self.ring {
            Some(ring) => (None, None, ring.clone()),
            None => {
                let first = KeyRing::create_at(self.id, info.next_epoch);
                let (next, previous) = first.next();
                let keys = WireNewKeys {
                    previous: Some(WirePreviousKey::new(&previous)),
                    wraps: wraps(&next, secrets).iter().map(WireKeyWrap::new).collect(),
                };
                (Some(next), Some(keys), first)
            }
        };
        draft.key_epoch = ring.as_ref().map(KeyRing::epoch);
        let list = AccessList::sign(&owner.device, Some(&self.list), draft).unwrap();
        let wrap = for_server.wrap_for(&info.server_key).unwrap();
        let preparation = Preparation {
            list: serde_json::from_str(&list.to_json()).unwrap(),
            keys,
            key: ConversionKey::new(&for_server.epoch(), &wrap),
        };
        let after = Self {
            id: self.id,
            list,
            ring,
        };
        (preparation, after)
    }

    async fn prepare(&self, store: &Store, owner: &Person, secrets: &[&ReceiveSecret]) -> Self {
        let (preparation, after) = self.preparation(store, owner, secrets).await;
        store
            .prepare_mode_change(&owner.principal, self.id, &preparation)
            .await
            .unwrap();
        after
    }

    /// 切り替えた後の置き場について、鍵を開けて写しを確かめ、報告する
    async fn confirm(&self, store: &Store, person: &Person, secret: &ReceiveSecret) {
        let info = store.mode_change(&person.principal, self.id).await.unwrap();
        let (preparation, sample) = info.prepared.unwrap();
        let list = AccessList::from_json(&preparation.list.to_string()).unwrap();
        let keys = preparation.keys.unwrap();
        let wraps: Vec<_> = keys.wraps.iter().map(|w| w.parse().unwrap()).collect();
        let previous = [keys.previous.unwrap().parse().unwrap()];
        let ring = KeyRing::open(
            self.id,
            &list.access.key_epoch.unwrap(),
            &wraps,
            &previous,
            secret,
        )
        .unwrap();
        let mut opened = 0;
        if let Some(sample) = sample {
            ring.unseal(sample.item).unwrap().check_readable().unwrap();
            opened = sample.seq;
        }
        let report = ChangeReport::sign(&person.device, self.id, list.hash(), opened);
        store
            .confirm_mode_change(&person.principal, self.id, &report)
            .await
            .unwrap();
    }
}

async fn need(store: &Store, person: &Person, space: SpaceId) -> Option<ChangeNeed> {
    let status = store.status(&person.principal).await.unwrap();
    status
        .into_iter()
        .find(|s| s.space == space)
        .unwrap()
        .change
}

/// 進めるものが無くなるまで変換する
async fn convert(store: &Store) {
    let worker = Uuid::new_v4();
    for _ in 0..1000 {
        // 前の担当の期限を待たない
        release(store, worker).await;
        if !store.convert(worker, &fast()).await.unwrap().did_work {
            return;
        }
    }
    panic!("the conversion does not end");
}

/// テストの間だけ、前の担当が落ちてから時間がたったことにする
async fn release(store: &Store, worker: Uuid) {
    store.take_over(worker).await.unwrap();
}

async fn execute(database: &TestDatabase, statement: &str) -> u64 {
    let db = Database::connect(&database.url).await.unwrap();
    let changed = db.execute_unprepared(statement).await.unwrap();
    db.close().await.unwrap();
    changed.rows_affected()
}

/// 用意ができて、命令を待つところまで進める
async fn make_ready(store: &Store, space: &Space, owner: &Person, secret: &ReceiveSecret) -> Space {
    let after = space.prepare(store, owner, &[secret]).await;
    convert(store).await;
    if after.ring.is_some() {
        assert_eq!(
            need(store, owner, space.id).await,
            Some(ChangeNeed::Confirm)
        );
        after.confirm(store, owner, secret).await;
    }
    after
}

async fn content_is_the_same_after_the_switch(database: &TestDatabase) {
    let store = database.store().await;
    let (owner, secret) = receiver(&store).await;
    store
        .set_content_target(ContentMode::Readable)
        .await
        .unwrap();
    let mut space = Space::create(&store, &owner, BOTH[0], vec![], &[&secret]).await;
    let mut writer = Writer::new(&owner.device);
    let mut written = Vec::new();
    // 往復する。鍵の世代は前に使ったものに戻らない
    let mut last_epoch = 0;
    for target in [BOTH[1], BOTH[0], BOTH[1]] {
        for n in 0..10 {
            let item = writer.write(&format!("before {n}"));
            push(&store, &owner, space.id, &space.seal(item.clone())).await;
            written.push(item);
        }
        store.set_content_target(target).await.unwrap();
        assert_eq!(
            need(&store, &owner, space.id).await,
            Some(ChangeNeed::Prepare)
        );
        assert!(matches!(
            store.switch_content(false, &fast()).await,
            Err(StoreError::NotReady(_))
        ));
        let after = make_ready(&store, &space, &owner, &secret).await;
        assert!(store.content_status().await.unwrap().is_ready());
        // 命令までは今の方式のまま。その間に届いた分も写る
        let late = writer.write("late");
        assert!(matches!(
            push(&store, &owner, space.id, &after.seal(late.clone())).await,
            PushOutcome::Rejected(RejectReason::WrongMode)
        ));
        push(&store, &owner, space.id, &space.seal(late.clone())).await;
        written.push(late);
        assert_eq!(store.content().await.unwrap().content, other(target));

        let report = store.switch_content(false, &fast()).await.unwrap();
        assert_eq!((report.switched, report.left), (1, 0));
        assert!(report.longest_wait < Duration::from_secs(1));
        assert_eq!(store.content().await.unwrap().content, target);
        assert_eq!(need(&store, &owner, space.id).await, None);
        let status = &store.status(&owner.principal).await.unwrap()[0];
        assert_eq!((status.mode, status.are_keys_due), (target, false));
        assert_eq!(status.access_seq, after.list.seq);
        let items = all_items(&store, &owner, space.id).await;
        if let Some(ring) = &after.ring {
            assert!(ring.epoch().epoch > last_epoch);
            last_epoch = ring.epoch().epoch;
            // 預けてある包みから開けられる
            let kept = store.space_keys(&owner.principal, space.id).await.unwrap();
            let opened = KeyRing::open(
                space.id,
                &ring.epoch(),
                &kept.wraps,
                &kept.previous,
                &secret,
            )
            .unwrap();
            assert!(items.iter().all(|item| item.body.mode() == target));
            for item in &items {
                opened.unseal(item.clone()).unwrap();
            }
        }
        let items: Vec<_> = items.into_iter().map(|item| after.unseal(item)).collect();
        assert_eq!(items, written);
        space = after;
        // もう一度命令しても、することは無い
        assert_eq!(
            store.switch_content(false, &fast()).await.unwrap().switched,
            0
        );
    }
    store.close().await.unwrap();
}

async fn nothing_is_lost_while_devices_write(database: &TestDatabase) {
    // 書き込みに追い付ける量
    let limits = ConversionLimits {
        spare_bytes: 0,
        ..ConversionLimits::default()
    };
    for mode in BOTH {
        let store = database.store().await;
        let (owner, secret) = receiver(&store).await;
        let mut guests = Vec::new();
        for _ in 0..3 {
            guests.push(receiver(&store).await);
        }
        let members = guests
            .iter()
            .map(|(guest, _)| guest.as_member(MemberRole::Editor))
            .collect();
        let secrets: Vec<_> = std::iter::once(&secret)
            .chain(guests.iter().map(|(_, secret)| secret))
            .collect();
        reset(&store, mode).await;
        let space = Space::create(&store, &owner, mode, members, &secrets).await;
        store.set_content_target(other(mode)).await.unwrap();
        let after = space.prepare(&store, &owner, &secrets).await;

        let is_done = Arc::new(AtomicBool::new(false));
        let mut writers = Vec::new();
        for (guest, _) in guests {
            let store = store.clone();
            let is_done = is_done.clone();
            let mut spaces = vec![after.clone(), space.clone()];
            writers.push(tokio::spawn(async move {
                let mut writer = Writer::new(&guest.device);
                let mut written = Vec::new();
                // 切り替えた後も少し続ける
                let mut after_switch = 0;
                while after_switch < 5 {
                    let item = writer.write(&format!("task {}", written.len()));
                    written.push(item.clone());
                    loop {
                        let now = spaces.last().unwrap();
                        match push(&store, &guest, now.id, &now.seal(item.clone())).await {
                            PushOutcome::Stored(_) => break,
                            PushOutcome::Rejected(RejectReason::WrongMode) if spaces.len() > 1 => {
                                spaces.pop();
                            }
                            other => panic!("{other:?}"),
                        }
                    }
                    if is_done.load(Ordering::Relaxed) {
                        after_switch += 1;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert_eq!(spaces.len(), 1);
                written
            }));
        }
        let worker = Uuid::new_v4();
        release(&store, worker).await;
        let mut report = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while tokio::time::Instant::now() < deadline {
            // 書き込みに追い付けないと、1 巡が終わらなくなる
            tokio::time::timeout_at(deadline, store.convert(worker, &limits))
                .await
                .expect("the conversion keeps up with the devices")
                .unwrap();
            if need(&store, &owner, space.id).await == Some(ChangeNeed::Confirm) {
                after.confirm(&store, &owner, &secret).await;
            }
            if store.content_status().await.unwrap().is_ready() {
                let result = store.switch_content(false, &limits).await.unwrap();
                if result.switched == 1 {
                    report = Some(result);
                    break;
                }
            }
        }
        let report = report.expect("the space switches while devices write");
        assert!(report.longest_wait < Duration::from_secs(1), "{report:?}");
        is_done.store(true, Ordering::Relaxed);
        let mut written = Vec::new();
        for writer in writers {
            written.extend(writer.await.unwrap());
        }
        let mut items = Vec::new();
        for item in all_items(&store, &owner, space.id).await {
            items.push(after.unseal(item));
        }
        assert_eq!(items.len(), written.len());
        assert!(written.iter().all(|item| items.contains(item)));
        store
            .delete_space(&owner.principal, space.id)
            .await
            .unwrap();
        store.close().await.unwrap();
    }
}

/// 置き場の無いサーバの方式を決める
async fn reset(store: &Store, mode: ContentMode) {
    store.set_content_target(mode).await.unwrap();
    assert_eq!(store.content().await.unwrap().content, mode);
}

async fn a_conversion_survives_being_killed(database: &TestDatabase) {
    for mode in BOTH {
        let store = database.store().await;
        let (owner, secret) = receiver(&store).await;
        reset(&store, mode).await;
        let space = Space::create(&store, &owner, mode, vec![], &[&secret]).await;
        let mut writer = Writer::new(&owner.device);
        let written: Vec<_> = (0..60)
            .map(|n| writer.write(&format!("task {n}")))
            .collect();
        for item in &written {
            push(&store, &owner, space.id, &space.seal(item.clone())).await;
        }
        store.set_content_target(other(mode)).await.unwrap();
        let after = space.prepare(&store, &owner, &[&secret]).await;
        store.close().await.unwrap();

        // 長さを変えながら途中で止め、つなぎ直して続ける。切り替えの命令の途中でも止める
        let mut kills = 0;
        for round in 0u64.. {
            assert!(round < 2000, "the conversion does not end");
            let store = database.store().await;
            let worker = Uuid::new_v4();
            release(&store, worker).await;
            let step = async {
                store.convert(worker, &fast()).await.unwrap();
                if need(&store, &owner, space.id).await == Some(ChangeNeed::Confirm) {
                    after.confirm(&store, &owner, &secret).await;
                }
                if store.content_status().await.unwrap().is_ready() {
                    store.switch_content(false, &fast()).await.unwrap();
                }
            };
            let limit = Duration::from_millis(2 + round * 2);
            if tokio::time::timeout(limit, step).await.is_err() {
                kills += 1;
            }
            let status = store.content_status().await.unwrap();
            store.close().await.unwrap();
            if status.done == 1 {
                break;
            }
        }
        assert!(kills > 3, "stopped only {kills} times");
        let store = database.store().await;
        let items: Vec<_> = all_items(&store, &owner, space.id)
            .await
            .into_iter()
            .map(|item| after.unseal(item))
            .collect();
        assert_eq!(items, written);
        store
            .delete_space(&owner.principal, space.id)
            .await
            .unwrap();
        store.close().await.unwrap();
    }
}

async fn damage_is_found_before_the_switch(database: &TestDatabase) {
    for mode in BOTH {
        let target = other(mode).as_str();
        let store = database.store().await;
        let (owner, secret) = receiver(&store).await;
        reset(&store, mode).await;
        let space = Space::create(&store, &owner, mode, vec![], &[&secret]).await;
        let mut writer = Writer::new(&owner.device);
        for n in 0..5 {
            let item = space.seal(writer.write(&format!("task {n}")));
            push(&store, &owner, space.id, &item).await;
        }
        store.set_content_target(other(mode)).await.unwrap();
        let after = make_ready(&store, &space, &owner, &secret).await;
        let damages = [
            // 本体を別の荷のものにする
            format!(
                "UPDATE item_bodies SET body = (SELECT b.body FROM item_bodies b \
                 WHERE b.space_id = item_bodies.space_id AND b.mode = '{target}' AND b.seq = 2) \
                 WHERE mode = '{target}' AND seq = 3"
            ),
            // 1 つ抜く
            format!("DELETE FROM item_bodies WHERE mode = '{target}' AND seq = 4"),
        ];
        for damage in &damages {
            assert_eq!(execute(database, damage).await, 1);
            // 命令は通っても、合わない置き場は変えない
            let report = store.switch_content(false, &fast()).await.unwrap();
            assert_eq!((report.switched, report.left), (0, 1), "{damage}");
            assert_eq!(store.status(&owner.principal).await.unwrap()[0].mode, mode);
            // 残っている命令で、作り直した後に自動で切り替わらないように戻す
            hold(database, mode).await;
            let status = store.content_status().await.unwrap();
            if damage == &damages[0] {
                // 1 度目は作り直す
                assert_eq!(status.unfinished[0].reason, WaitingReason::Converting);
                convert(&store).await;
                if after.ring.is_some() {
                    after.confirm(&store, &owner, &secret).await;
                }
                assert!(store.content_status().await.unwrap().is_ready());
            } else {
                assert_eq!(status.unfinished[0].reason, WaitingReason::CopyDiffers);
                assert!(matches!(
                    store.switch_content(false, &fast()).await,
                    Err(StoreError::NotReady(_))
                ));
            }
        }
        // 運営者がもう一度試させる
        store.pause_content_change(false).await.unwrap();
        convert(&store).await;
        if after.ring.is_some() {
            after.confirm(&store, &owner, &secret).await;
            // 包みが 1 つ欠ければ、準備からやり直す
            assert_eq!(
                execute(
                    database,
                    "UPDATE space_changes SET preparation = \
                     REPLACE(preparation, '\"recipient\":\"', '\"recipient\":\"0')"
                )
                .await,
                1
            );
            assert!(store.switch_content(true, &fast()).await.is_err());
            assert_eq!(store.status_mode(&owner, space.id).await, mode);
            execute(database, "DELETE FROM space_changes").await;
            hold(database, mode).await;
            make_ready(&store, &space, &owner, &secret).await;
        }
        let report = store.switch_content(false, &fast()).await.unwrap();
        assert_eq!(report.switched, 1);
        store
            .delete_space(&owner.principal, space.id)
            .await
            .unwrap();
        store.close().await.unwrap();
    }
}

trait ModeOf {
    async fn status_mode(&self, person: &Person, space: SpaceId) -> ContentMode;
}

impl ModeOf for Store {
    async fn status_mode(&self, person: &Person, space: SpaceId) -> ContentMode {
        // 壊れた準備は所有者への知らせを妨げるので、荷の方式で見る
        let page = self
            .items_after(&person.principal, space, 0, Default::default())
            .await
            .unwrap();
        page.items[0].item.body.mode()
    }
}

/// 切り替えの命令を出す前に戻す
async fn hold(database: &TestDatabase, content: ContentMode) {
    let content = content.as_str();
    execute(
        database,
        &format!("UPDATE content_state SET content = '{content}'"),
    )
    .await;
}

async fn damaged_sources_are_told_apart(database: &TestDatabase) {
    for mode in BOTH {
        let store = database.store().await;
        let (owner, secret) = receiver(&store).await;
        reset(&store, mode).await;
        let space = Space::create(&store, &owner, mode, vec![], &[&secret]).await;
        let mut writer = Writer::new(&owner.device);
        for n in 0..3 {
            let item = space.seal(writer.write(&format!("task {n}")));
            push(&store, &owner, space.id, &item).await;
        }
        let other_record = writer.write("elsewhere").record.to_json_line();
        // 記録が別のものになると、元の本体も開かない
        let changed = execute(
            database,
            &format!("UPDATE items SET record = '{other_record}' WHERE seq = 2"),
        )
        .await;
        assert_eq!(changed, 1);
        store.set_content_target(other(mode)).await.unwrap();
        space.prepare(&store, &owner, &[&secret]).await;
        convert(&store).await;
        let status = store.content_status().await.unwrap();
        assert_eq!(status.unfinished[0].reason, WaitingReason::SourceDamaged);
        assert!(!status.is_ready());
        store
            .delete_space(&owner.principal, space.id)
            .await
            .unwrap();
        store.close().await.unwrap();
    }
}

/// 1 度に読む数や量で区切られても、抜けずに確かめて切り替わる
async fn items_are_checked_in_parts(database: &TestDatabase) {
    for mode in BOTH {
        for (batch_items, batch_bytes) in [(3, usize::MAX), (64, 1), (64, 1000)] {
            let store = database.store().await;
            let limits = ConversionLimits {
                batch_items,
                batch_bytes,
                ..fast()
            };
            let (owner, secret) = receiver(&store).await;
            reset(&store, mode).await;
            let space = Space::create(&store, &owner, mode, vec![], &[&secret]).await;
            let mut writer = Writer::new(&owner.device);
            for n in 0..10 {
                let item = space.seal(writer.write(&"x".repeat(n * 50)));
                push(&store, &owner, space.id, &item).await;
            }
            store.set_content_target(other(mode)).await.unwrap();
            make_ready(&store, &space, &owner, &secret).await;
            // 数が合うことは、切り替えるときに確かめている
            let report = store.switch_content(false, &limits).await.unwrap();
            assert_eq!((report.switched, report.left), (1, 0));
            store
                .delete_space(&owner.principal, space.id)
                .await
                .unwrap();
            store.close().await.unwrap();
        }
    }
}

async fn a_change_of_people_starts_over(database: &TestDatabase) {
    for mode in BOTH {
        let store = database.store().await;
        let (owner, secret) = receiver(&store).await;
        let (guest, tablet) = receiver(&store).await;
        reset(&store, mode).await;
        let members = vec![guest.as_member(MemberRole::Editor)];
        let secrets = [&secret, &tablet];
        let space = Space::create(&store, &owner, mode, members, &secrets).await;
        let item = space.seal(Writer::new(&owner.device).write("task"));
        push(&store, &owner, space.id, &item).await;
        store.set_content_target(other(mode)).await.unwrap();
        let after = space.prepare(&store, &owner, &secrets).await;
        convert(&store).await;
        if after.ring.is_some() {
            assert_eq!(
                need(&store, &guest, space.id).await,
                Some(ChangeNeed::Confirm)
            );
            after.confirm(&store, &guest, &tablet).await;
        }
        assert!(store.content_status().await.unwrap().is_ready());

        // メンバーを外す。封をしていれば、鍵の世代も替わる
        let mut draft = space.list.access.clone();
        draft.members.clear();
        let (ring, keys) = match &space.ring {
            None => (None, None),
            Some(ring) => {
                let (next, previous) = ring.next();
                let keys = NewKeys {
                    previous: Some(previous),
                    wraps: wraps(&next, &[&secret]),
                };
                (Some(next), Some(keys))
            }
        };
        draft.key_epoch = ring.as_ref().map(KeyRing::epoch);
        let list = AccessList::sign(&owner.device, Some(&space.list), draft).unwrap();
        store
            .put_access(&owner.principal, &list, keys.as_ref())
            .await
            .unwrap();
        assert_eq!(
            need(&store, &owner, space.id).await,
            Some(ChangeNeed::Prepare)
        );
        assert!(matches!(
            store.switch_content(false, &fast()).await,
            Err(StoreError::NotReady(_))
        ));
        let space = Space {
            id: space.id,
            list,
            ring,
        };
        make_ready(&store, &space, &owner, &secret).await;
        let report = store.switch_content(false, &fast()).await.unwrap();
        assert_eq!(report.switched, 1);
        assert!(matches!(
            store
                .items_after(&guest.principal, space.id, 0, Default::default())
                .await,
            Err(StoreError::NotFound)
        ));
        store
            .delete_space(&owner.principal, space.id)
            .await
            .unwrap();
        store.close().await.unwrap();
    }
}

async fn a_new_device_starts_over(database: &TestDatabase) {
    let store = database.store().await;
    let (owner, secret) = receiver(&store).await;
    reset(&store, ContentMode::Readable).await;
    let space = Space::create(&store, &owner, ContentMode::Readable, vec![], &[]).await;
    store.set_content_target(ContentMode::Sealed).await.unwrap();
    make_ready(&store, &space, &owner, &secret).await;
    let tablet = ReceiveSecret::generate();
    let entry = KeyEntry::receive(owner.principal.user, tablet.public_key(), &owner.recovery);
    store
        .add_key_entries(&owner.principal, &[entry])
        .await
        .unwrap();
    // 新しい端末あての包みが無いまま切り替えない
    assert_eq!(
        need(&store, &owner, space.id).await,
        Some(ChangeNeed::Prepare)
    );
    let (lacking, _) = space.preparation(&store, &owner, &[&secret]).await;
    assert!(matches!(
        store
            .prepare_mode_change(&owner.principal, space.id, &lacking)
            .await,
        Err(StoreError::Invalid(_))
    ));
    let after = space.prepare(&store, &owner, &[&secret, &tablet]).await;
    convert(&store).await;
    after.confirm(&store, &owner, &tablet).await;
    let report = store.switch_content(false, &fast()).await.unwrap();
    assert_eq!(report.switched, 1);
    assert!(!store.status(&owner.principal).await.unwrap()[0].are_keys_due);
    store.close().await.unwrap();
}

async fn unfinished_spaces_follow_later(database: &TestDatabase) {
    for mode in BOTH {
        let store = database.store().await;
        let (owner, secret) = receiver(&store).await;
        let (absent, tablet) = receiver(&store).await;
        reset(&store, mode).await;
        let space = Space::create(&store, &owner, mode, vec![], &[&secret]).await;
        let left = Space::create(&store, &absent, mode, vec![], &[&tablet]).await;
        store.set_content_target(other(mode)).await.unwrap();
        make_ready(&store, &space, &owner, &secret).await;
        let Err(StoreError::NotReady(why)) = store.switch_content(false, &fast()).await else {
            panic!("switched although a space was not ready");
        };
        assert!(why.contains("1 of 2") && why.contains("owner"), "{why}");
        assert_eq!(store.content().await.unwrap().content, mode);

        let report = store.switch_content(true, &fast()).await.unwrap();
        assert_eq!((report.switched, report.left), (1, 1));
        // 新しい置き場は新しい方式。残した置き場は今の方式のまま
        assert_eq!(store.content().await.unwrap().content, other(mode));
        let mut writer = Writer::new(&absent.device);
        let early = writer.write("early");
        assert_eq!(
            push(&store, &absent, left.id, &left.seal(early.clone())).await,
            PushOutcome::Stored(1)
        );
        // 用意ができたら、命令なしで切り替わる
        let after = make_ready(&store, &left, &absent, &tablet).await;
        convert(&store).await;
        let status = store.content_status().await.unwrap();
        assert_eq!((status.spaces, status.done), (2, 2));
        let items = all_items(&store, &absent, left.id).await;
        assert_eq!(after.unseal(items[0].clone()), early);
        for (person, space) in [(&owner, space.id), (&absent, left.id)] {
            store.delete_space(&person.principal, space).await.unwrap();
        }
        store.close().await.unwrap();
    }
}

async fn going_back_drops_the_copies(database: &TestDatabase) {
    for mode in BOTH {
        let store = database.store().await;
        let (owner, secret) = receiver(&store).await;
        reset(&store, mode).await;
        let space = Space::create(&store, &owner, mode, vec![], &[&secret]).await;
        let mut writer = Writer::new(&owner.device);
        let first = writer.write("first");
        push(&store, &owner, space.id, &space.seal(first.clone())).await;
        store.set_content_target(other(mode)).await.unwrap();
        make_ready(&store, &space, &owner, &secret).await;
        store.set_content_target(mode).await.unwrap();

        let count = |what: &str| {
            let statement = format!("DELETE FROM {what}");
            async move { execute(database, &statement).await }
        };
        assert_eq!(
            count(&format!(
                "item_bodies WHERE mode = '{}'",
                other(mode).as_str()
            ))
            .await,
            0
        );
        assert_eq!(
            count("server_secrets WHERE name = 'content_change_key'").await,
            0
        );
        assert_eq!(count("space_changes WHERE preparation <> ''").await, 0);
        assert!(matches!(
            store.mode_change(&owner.principal, space.id).await,
            Err(StoreError::OtherMode)
        ));
        let second = writer.write("second");
        push(&store, &owner, space.id, &space.seal(second.clone())).await;
        let items: Vec<_> = all_items(&store, &owner, space.id)
            .await
            .into_iter()
            .map(|item| space.unseal(item))
            .collect();
        assert_eq!(items, [first, second]);

        if let Some(ring) = &space.ring {
            // サーバの知った鍵を、所有者が替えるまで知らせ続ける
            assert_eq!(
                need(&store, &owner, space.id).await,
                Some(ChangeNeed::RenewKey)
            );
            let (next, previous) = ring.next();
            let mut draft = space.list.access.clone();
            draft.key_epoch = Some(next.epoch());
            let list = AccessList::sign(&owner.device, Some(&space.list), draft).unwrap();
            let keys = NewKeys {
                previous: Some(previous),
                wraps: wraps(&next, &[&secret]),
            };
            store
                .put_access(&owner.principal, &list, Some(&keys))
                .await
                .unwrap();
        }
        assert_eq!(need(&store, &owner, space.id).await, None);
        store
            .delete_space(&owner.principal, space.id)
            .await
            .unwrap();
        store.close().await.unwrap();
    }
}

async fn only_the_owner_prepares_and_only_readers_confirm(database: &TestDatabase) {
    let store = database.store().await;
    let (owner, secret) = receiver(&store).await;
    let (guest, tablet) = receiver(&store).await;
    let (stranger, _) = receiver(&store).await;
    reset(&store, ContentMode::Readable).await;
    let members = vec![guest.as_member(MemberRole::Viewer)];
    let secrets = [&secret, &tablet];
    let space = Space::create(&store, &owner, ContentMode::Readable, members, &secrets).await;
    let item = Writer::new(&owner.device).write("task");
    push(&store, &owner, space.id, &item).await;
    let id = space.id;
    assert!(matches!(
        store.mode_change(&owner.principal, id).await,
        Err(StoreError::OtherMode)
    ));
    store.set_content_target(ContentMode::Sealed).await.unwrap();
    assert_eq!(need(&store, &guest, id).await, None);
    assert!(matches!(
        store.mode_change(&stranger.principal, id).await,
        Err(StoreError::NotFound)
    ));

    let (good, after) = space.preparation(&store, &owner, &secrets).await;
    assert!(matches!(
        store.prepare_mode_change(&guest.principal, id, &good).await,
        Err(StoreError::NotAllowed(_))
    ));
    // メンバーを増やした一覧、ほかの人の署名、開かない鍵は預からない
    let resign = |signer: &Person, change: fn(&mut AccessListDraft)| {
        let mut draft = after.list.access.clone();
        change(&mut draft);
        let list = AccessList::sign(&signer.device, Some(&space.list), draft).unwrap();
        Preparation {
            list: serde_json::from_str(&list.to_json()).unwrap(),
            ..good.clone()
        }
    };
    let mut unopened = good.clone();
    unopened.key.commitment = "00".repeat(32);
    for wrong in [
        resign(&owner, |draft| draft.members.clear()),
        resign(&guest, |_| {}),
        unopened,
    ] {
        assert!(matches!(
            store
                .prepare_mode_change(&owner.principal, id, &wrong)
                .await,
            Err(StoreError::Invalid(_))
        ));
    }
    store
        .prepare_mode_change(&owner.principal, id, &good)
        .await
        .unwrap();
    // 所有者の別の端末が遅れて送っても、進んだものを壊さない
    convert(&store).await;
    let (again, _) = space.preparation(&store, &owner, &secrets).await;
    store
        .prepare_mode_change(&owner.principal, id, &again)
        .await
        .unwrap();
    assert_eq!(need(&store, &guest, id).await, Some(ChangeNeed::Confirm));

    let hash = after.list.hash();
    for (reporter, signer, list, opened) in [
        (&stranger, &stranger, hash, 1),
        (&guest, &owner, hash, 1),
        (&guest, &guest, [0; 32], 1),
        (&guest, &guest, hash, 0),
        (&guest, &guest, hash, 2),
    ] {
        let report = ChangeReport::sign(&signer.device, id, list, opened);
        assert!(
            store
                .confirm_mode_change(&reporter.principal, id, &report)
                .await
                .is_err()
        );
    }
    assert!(!store.content_status().await.unwrap().is_ready());
    after.confirm(&store, &guest, &tablet).await;
    assert!(store.content_status().await.unwrap().is_ready());
    store.close().await.unwrap();
}

async fn conversion_waits_for_disk_space_and_the_operator(database: &TestDatabase) {
    let store = database.store().await;
    let (owner, secret) = receiver(&store).await;
    reset(&store, ContentMode::Readable).await;
    let space = Space::create(&store, &owner, ContentMode::Readable, vec![], &[]).await;
    let item = Writer::new(&owner.device).write("task");
    push(&store, &owner, space.id, &item).await;
    store.set_content_target(ContentMode::Sealed).await.unwrap();
    space.prepare(&store, &owner, &[&secret]).await;
    store.pause_content_change(true).await.unwrap();
    let worker = Uuid::new_v4();
    let progress = store.convert(worker, &fast()).await.unwrap();
    assert!(progress.is_changing && !progress.did_work);
    store.pause_content_change(false).await.unwrap();
    // 担当のサーバが動いている間、ほかのサーバは進めない
    let other = store.convert(Uuid::new_v4(), &fast()).await.unwrap();
    assert!(!other.did_work);

    if database.url.starts_with("sqlite") {
        let full = ConversionLimits {
            spare_bytes: u64::MAX,
            ..fast()
        };
        assert!(!store.convert(worker, &full).await.unwrap().did_work);
        let status = store.content_status().await.unwrap();
        assert_eq!(status.problem.as_deref(), Some("not_enough_disk_space"));
        assert_eq!(status.items_behind, 1);
    }
    assert!(store.convert(worker, &fast()).await.unwrap().did_work);
    let status = store.content_status().await.unwrap();
    assert_eq!((status.problem, status.items_behind), (None, 0));
    store.close().await.unwrap();
}

async fn old_copies_are_kept_for_a_while(database: &TestDatabase) {
    for mode in BOTH {
        let store = database.store().await;
        let (owner, secret) = receiver(&store).await;
        reset(&store, mode).await;
        let space = Space::create(&store, &owner, mode, vec![], &[&secret]).await;
        let mut writer = Writer::new(&owner.device);
        let item = writer.write("task");
        push(&store, &owner, space.id, &space.seal(item.clone())).await;
        store.set_content_target(other(mode)).await.unwrap();
        let info = store.mode_change(&owner.principal, space.id).await.unwrap();
        let after = make_ready(&store, &space, &owner, &secret).await;
        store.switch_content(false, &fast()).await.unwrap();

        if let Some(ring) = &after.ring {
            // 切り替えた後の荷は、サーバに渡した変換用の鍵では開かない
            let new = ring.seal(writer.write("secret"));
            push(&store, &owner, space.id, &new).await;
            assert_ne!(ring.epoch().epoch, info.next_epoch);
            let kept = store.space_keys(&owner.principal, space.id).await.unwrap();
            let recipients: Vec<_> = kept.wraps.iter().map(|wrap| wrap.recipient).collect();
            assert_eq!(recipients, [secret.public_key()]);
            assert!(!recipients.contains(&info.server_key));
        }
        let early = store
            .finalize_content(Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!((early.cleaned, early.kept), (0, 1));
        assert_eq!(store.content_status().await.unwrap().kept_copies, 1);
        tokio::time::sleep(Duration::from_millis(5)).await;
        let done = store.finalize_content(Duration::ZERO).await.unwrap();
        assert_eq!((done.cleaned, done.kept), (1, 0));
        for what in [
            format!("item_bodies WHERE mode = '{}'", mode.as_str()),
            "server_secrets WHERE name = 'content_change_key'".into(),
            "space_changes".into(),
        ] {
            assert_eq!(
                execute(database, &format!("DELETE FROM {what}")).await,
                0,
                "{what}"
            );
        }
        let items = all_items(&store, &owner, space.id).await;
        assert_eq!(after.unseal(items[0].clone()), item);
        store
            .delete_space(&owner.principal, space.id)
            .await
            .unwrap();
        store.close().await.unwrap();
    }
}

async fn an_empty_server_changes_at_once(database: &TestDatabase) {
    let store = database.store().await;
    for mode in [BOTH[0], BOTH[1], BOTH[0]] {
        store.set_content_target(mode).await.unwrap();
        let state = store.content().await.unwrap();
        assert_eq!((state.content, state.target), (mode, mode));
    }
    // つなぎ直しても覚えている
    store.close().await.unwrap();
    let store = database.store().await;
    assert_eq!(store.content().await.unwrap().content, BOTH[0]);
    store.close().await.unwrap();
}
