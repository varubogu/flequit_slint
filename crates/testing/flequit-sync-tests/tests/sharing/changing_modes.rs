//! 使いながら、サーバの方式を両方向へ変えるテスト

use std::time::Duration;

use flequit_server::store::{ContentStatus, WaitingReason};
use uuid::Uuid;

use super::*;

in_both_modes! {
    people_keep_working_through_a_change
    a_space_left_behind_follows_later
    a_change_given_up_leaves_everything_usable
    a_new_device_joins_after_the_change
}

fn other(mode: ContentMode) -> ContentMode {
    match mode {
        ContentMode::Readable => ContentMode::Sealed,
        ContentMode::Sealed => ContentMode::Readable,
    }
}

fn limits() -> ConversionLimits {
    ConversionLimits {
        spare_bytes: 0,
        ..ConversionLimits::default()
    }
}

/// サーバの裏の処理を、することが無くなるまで進める
async fn convert(server: &Server, worker: Uuid) {
    while server
        .store
        .convert(worker, &limits())
        .await
        .unwrap()
        .did_work
    {}
}

async fn status(server: &Server) -> ContentStatus {
    server.store.content_status().await.unwrap()
}

async fn aim_at(server: &Server, mode: ContentMode) {
    server.store.set_content_target(mode).await.unwrap();
}

async fn switch(server: &Server, leave_unfinished: bool) {
    server
        .store
        .switch_content(leave_unfinished, &limits())
        .await
        .unwrap();
}

/// 運営者が中身を読める方式になることに同意する（聞かれていなければ何も起きない）
async fn consent(device: &Device) {
    server_sync::let_server_read(&device.repositories)
        .await
        .unwrap();
}

async fn asks(device: &Device) -> bool {
    let status = server_sync::status(&device.repositories).await.unwrap();
    status.asks_to_read
}

async fn is_hidden(device: &Device) -> Option<bool> {
    let status = server_sync::status(&device.repositories).await.unwrap();
    status.hides_content
}

/// 全員の端末と裏の処理を、切り替えられるようになるまで進める
async fn get_ready(server: &Server, devices: &[&Device], worker: Uuid) {
    for device in devices {
        device.sync().await;
        consent(device).await;
    }
    for _ in 0..3 {
        for device in devices {
            device.sync().await;
        }
        convert(server, worker).await;
    }
    let status = status(server).await;
    assert!(status.is_ready(), "{status:?}");
}

async fn principal(device: &Device) -> Principal {
    let id = device.user().await;
    let user = device.repositories.users.find_by_id(&id).await.unwrap();
    Principal {
        user: id,
        root: KeyId::from_hex(&user.unwrap().signing_root.unwrap()).unwrap(),
    }
}

async fn assert_all_in(server: &Server, person: &Device, mode: ContentMode) {
    let person = principal(person).await;
    let spaces = server.store.status(&person).await.unwrap();
    assert!(!spaces.is_empty());
    for space in spaces {
        assert_eq!(space.mode, mode);
        let page = server
            .store
            .items_after(&person, space.space, 0, Default::default())
            .await
            .unwrap();
        assert!(page.items.iter().all(|item| item.item.body.mode() == mode));
    }
}

async fn people_keep_working_through_a_change(from: ContentMode) {
    let server = Server::start(from).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let everyone = [&ann, &bob, &cid];
    let (to, worker) = (other(from), Uuid::new_v4());

    aim_at(&server, to).await;
    bob.rename(&project, "Before the copy").await;
    get_ready(&server, &everyone, worker).await;

    // 用意ができた後も、切り替えるまで今の方式で送れる
    assert_all_in(&server, &ann, from).await;
    bob.rename(&project, "After the copy").await;
    bob.sync().await;
    ann.sync().await;
    assert_eq!(name_of(&ann, &project).await, "After the copy");

    // 切り替えの間に手元で書いたものは、次の同期で新しい方式で届く
    bob.rename(&project, "During the switch").await;
    convert(&server, worker).await;
    switch(&server, false).await;
    bob.sync().await;
    for device in everyone {
        let report = device.sync().await.unwrap();
        assert!(!report.is_waiting_for_keys);
        assert_eq!(report.refused, None);
        assert_eq!(name_of(device, &project).await, "During the switch");
        assert!(!device.has_unsent().await);
        assert_eq!(is_hidden(device).await, Some(to == ContentMode::Sealed));
        assert!(!asks(device).await);
    }
    let done = status(&server).await;
    assert_eq!((done.content, done.done), (to, done.spaces));
    for person in everyone {
        assert_all_in(&server, person, to).await;
    }

    // 古い本体を消しても、外した人の扱いも、そのまま続けられる
    server.store.finalize_content(Duration::ZERO).await.unwrap();
    ann.set_role(&project, &cid, None).await;
    ann.sync().await;
    ann.rename(&project, "Without Cid").await;
    ann.sync().await;
    bob.sync().await;
    cid.sync().await;
    assert_eq!(name_of(&bob, &project).await, "Without Cid");
    assert_eq!(name_of(&cid, &project).await, "During the switch");
}

async fn a_space_left_behind_follows_later(from: ContentMode) {
    let server = Server::start(from).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let (to, worker) = (other(from), Uuid::new_v4());
    aim_at(&server, to).await;
    // Ann の端末だけ、しばらく開かれない
    for _ in 0..3 {
        for device in [&bob, &cid] {
            device.sync().await;
            consent(device).await;
        }
        convert(&server, worker).await;
    }
    let refused = server.store.switch_content(false, &limits()).await;
    assert!(refused.is_err());
    let reasons = status(&server).await.reasons();
    assert!(reasons.contains_key(&WaitingReason::WaitingForOwner));
    switch(&server, true).await;

    // 残った置き場も、前の方式のまま使える
    bob.rename(&project, "Left behind").await;
    bob.sync().await;
    cid.sync().await;
    assert_eq!(name_of(&cid, &project).await, "Left behind");
    assert_eq!(is_hidden(&bob).await, Some(false), "some of it is readable");

    // Ann が戻れば、命令をもう一度出さなくても切り替わる
    ann.sync().await;
    consent(&ann).await;
    for _ in 0..3 {
        ann.sync().await;
        convert(&server, worker).await;
    }
    let done = status(&server).await;
    assert_eq!(done.done, done.spaces, "{done:?}");
    ann.rename(&project, "Back again").await;
    for device in [&ann, &bob, &cid] {
        device.sync().await;
        assert_eq!(name_of(device, &project).await, "Back again");
    }
    assert_all_in(&server, &ann, to).await;
}

async fn a_change_given_up_leaves_everything_usable(from: ContentMode) {
    let server = Server::start(from).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let everyone = [&ann, &bob, &cid];
    let worker = Uuid::new_v4();
    let before = match from {
        ContentMode::Sealed => Some(epochs(&server, &ann, &project).await.0),
        ContentMode::Readable => None,
    };
    aim_at(&server, other(from)).await;
    get_ready(&server, &everyone, worker).await;
    aim_at(&server, from).await;

    ann.sync().await;
    ann.rename(&project, "As before").await;
    for device in everyone {
        device.sync().await;
        assert_eq!(name_of(device, &project).await, "As before");
        assert_eq!(is_hidden(device).await, Some(from == ContentMode::Sealed));
    }
    assert_all_in(&server, &ann, from).await;
    if let Some(before) = before {
        // サーバの知った鍵は、もう使わない
        let (epoch, items) = epochs(&server, &ann, &project).await;
        assert_eq!(epoch, before + 1);
        assert_eq!(items.last(), Some(&epoch));
        // 同意は 1 回の変更にだけ使う
        aim_at(&server, ContentMode::Readable).await;
        ann.sync().await;
        assert!(asks(&ann).await);
    }
}

async fn a_new_device_joins_after_the_change(from: ContentMode) {
    let server = Server::start(from).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    aim_at(&server, other(from)).await;
    get_ready(&server, &[&ann, &bob, &cid], Uuid::new_v4()).await;
    switch(&server, false).await;

    let second = Device::of("Bob's phone", "bob@example.com").await;
    second.log_in(&server, "authorize").await.unwrap();
    let code = second.confirmation_code().await.unwrap();
    // 切り替えた後、まだ 1 度も同期していない端末からでも承認できる
    let pending = server_sync::pending_devices(&bob.repositories, &bob.store)
        .await
        .unwrap();
    server_sync::approve_device(&bob.repositories, &bob.store, &pending[0].id, &code)
        .await
        .unwrap();
    bob.sync().await;
    second.sync().await;
    assert_eq!(name_of(&second, &project).await, "Trip");
    second.rename(&project, "From the phone").await;
    second.sync().await;
    ann.sync().await;
    assert_eq!(name_of(&ann, &project).await, "From the phone");
}

/// 同意するまでは、運営者に鍵を渡さず、読める方式にもならない
#[tokio::test(flavor = "multi_thread")]
async fn nothing_opens_up_without_consent() {
    let server = Server::start(ContentMode::Sealed).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    let everyone = [&ann, &bob, &cid];
    let worker = Uuid::new_v4();
    aim_at(&server, ContentMode::Readable).await;
    for _ in 0..2 {
        for device in everyone {
            device.sync().await;
            assert!(asks(device).await);
            assert_eq!(is_hidden(device).await, Some(true));
        }
        convert(&server, worker).await;
    }
    let waiting = status(&server).await;
    assert_eq!(waiting.unfinished.len() as u64, waiting.spaces);
    switch(&server, true).await;
    ann.rename(&project, "Still hidden").await;
    ann.sync().await;
    bob.sync().await;
    assert_eq!(name_of(&bob, &project).await, "Still hidden");
    assert_all_in(&server, &ann, ContentMode::Sealed).await;
    assert_eq!(*server.tampering.readable_pushes.lock().unwrap(), 0);
}

/// 所有者の署名が無い `readable` の一覧を見せられても、読める中身を送らない
#[tokio::test(flavor = "multi_thread")]
async fn a_made_up_list_opens_nothing() {
    let server = Server::start(ContentMode::Sealed).await;
    let (ann, bob, _, project) = three_people(&server).await;
    let person = principal(&ann).await;
    let doc = SignedDocumentId::for_filename(&DocumentType::Project(project).filename());
    let spaces = server.store.status(&person).await.unwrap();
    let space = spaces.iter().find(|space| space.doc == doc).unwrap();
    let lists = server
        .store
        .access_lists(&person, space.space, 0)
        .await
        .unwrap();
    let real = lists.last().unwrap();
    let mut draft = real.access.clone();
    draft.content = ContentMode::Readable;
    draft.key_epoch = None;
    let forged = AccessList::sign(&SecretKey::generate(), Some(real), draft).unwrap();
    *server.tampering.list.lock().unwrap() = Some(forged);

    aim_at(&server, ContentMode::Readable).await;
    for device in [&ann, &bob] {
        device.rename(&project, "Private").await;
        let report = device.sync().await.unwrap();
        assert!(report.is_waiting_for_keys, "it is not followed");
        assert!(device.has_unsent().await);
    }
    // 所有者が同意していても、一覧はサーバには作れない
    consent(&ann).await;
    ann.sync().await;
    assert!(ann.has_unsent().await);
    assert_eq!(*server.tampering.readable_pushes.lock().unwrap(), 0);

    // 細工が無くなれば、続きから送れる
    *server.tampering.list.lock().unwrap() = None;
    bob.sync().await;
    assert!(!bob.has_unsent().await);
}
