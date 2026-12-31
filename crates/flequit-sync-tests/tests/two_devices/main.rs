//! 自分の 2 台の端末が、サーバを挟んで同期する
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`

mod support;

use std::collections::HashSet;
use std::fs;
use std::time::Duration;

use flequit_core::facades::account_facades;
use flequit_core::facades::server_sync_facades::{
    self as server_sync, LoginOutcome, ServerNotices, ServerSyncError,
};
use flequit_core::ports::signing::SecretStore;
use flequit_repository::repositories::base_repository_trait::Repository;
use tokio::time::timeout;

use support::{ContentMode, Device, Server, paired, waiting};

in_both_modes! {
    changes_travel_both_ways
    edits_made_apart_come_together
    nothing_reaches_a_device_before_its_approval
    the_recovery_key_lets_a_device_in
    a_revoked_device_is_shut_out
    only_chosen_projects_are_on_the_server
    a_manual_project_waits_for_sync_now
    a_restored_server_is_filled_up_again
    a_device_that_forgot_catches_up
    signing_out_forgets_the_token_and_logging_in_again_goes_on
    a_lost_login_asks_to_log_in_again
    a_restarted_device_goes_on
    changes_are_signalled
    a_waiting_device_hears_of_its_approval
    a_full_server_takes_the_rest_once_there_is_room
    a_deleted_account_can_start_again
}

type Name = Option<&'static str>;

async fn name_on(device: &Device, project: &flequit_model::types::id_types::ProjectId, name: Name) {
    assert_eq!(device.project_name(project).await.as_deref(), name);
}

async fn changes_travel_both_ways(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    assert!(
        b.project_name(&project).await.is_some(),
        "B has A's project"
    );

    a.rename(&project, "From A").await;
    assert!(a.has_unsent().await);
    a.sync().await;
    assert!(!a.has_unsent().await);
    let report = b.sync().await.unwrap();
    assert_eq!(report.received.rebuilt_projects, [project]);
    name_on(&b, &project, Some("From A")).await;

    b.rename(&project, "From B").await;
    let report = b.sync().await.unwrap();
    assert!(report.sent_items > 0);
    assert_eq!(report.refused, None);
    let report = a.sync().await.unwrap();
    assert_eq!(report.received.quarantined_changes, 0);
    name_on(&a, &project, Some("From B")).await;

    // やり取りが終われば、もう何も動かない
    for device in [&b, &a, &b, &a] {
        device.sync().await;
    }
    for device in [&a, &b] {
        let report = device.sync().await.unwrap();
        assert_eq!(report, Default::default());
    }
}

/// 合図が 2 秒以内に届くか
async fn hears(notices: &mut impl ServerNotices) -> bool {
    timeout(Duration::from_secs(2), notices.changed())
        .await
        .expect("nothing came in time")
}

async fn hears_nothing(notices: &mut impl ServerNotices) {
    let heard = timeout(Duration::from_millis(500), notices.changed()).await;
    assert!(heard.is_err(), "{heard:?}");
}

async fn changes_are_signalled(content: ContentMode) {
    let mut server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    // やり取りを終わらせておく
    for device in [&b, &a, &b] {
        device.sync().await;
    }
    let mut to_a = a.listen().await;
    let mut to_b = b.listen().await;

    a.rename(&project, "From A").await;
    a.sync().await;
    assert!(hears(&mut to_b).await);
    b.sync().await;
    name_on(&b, &project, Some("From A")).await;
    // 自分の書き込みと、受け取っただけの同期では鳴らない
    hears_nothing(&mut to_a).await;

    // 切れている間の分は、つなぎ直した後の同期で届く
    server.stop().await;
    assert!(!hears(&mut to_b).await);
    server.resume().await;
    a.rename(&project, "Meanwhile").await;
    a.sync().await;
    let mut to_b = b.listen().await;
    b.sync().await;
    name_on(&b, &project, Some("Meanwhile")).await;

    // サインアウトすると終わる
    server_sync::sign_out(&b.repositories, &b.store)
        .await
        .unwrap();
    assert!(!hears(&mut to_b).await);
    let gone = server_sync::notices(&b.repositories, &b.store).await;
    assert!(gone.unwrap().is_none());
}

async fn a_waiting_device_hears_of_its_approval(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = waiting(&server).await;
    let mut to_b = b.listen().await;
    let code = b.confirmation_code().await.unwrap();
    let pending = server_sync::pending_devices(&a.repositories, &a.store)
        .await
        .unwrap();
    server_sync::approve_device(&a.repositories, &a.store, &pending[0].id, &code)
        .await
        .unwrap();
    // 読めるものが変わったので、つなぎ直す
    assert!(!hears(&mut to_b).await);
    b.listen().await;
    b.sync().await;
    assert!(b.project_name(&project).await.is_some());
}

async fn edits_made_apart_come_together(content: ContentMode) {
    let mut server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    server.stop().await;
    a.rename(&project, "From A").await;
    b.rename(&project, "From B").await;
    assert!(matches!(
        a.try_sync().await,
        Err(ServerSyncError::Unreachable(_))
    ));
    assert!(a.has_unsent().await);
    server.resume().await;

    for device in [&a, &b, &a] {
        device.sync().await;
    }
    let name = a.project_name(&project).await;
    assert_eq!(name, b.project_name(&project).await);
    assert!(!a.has_unsent().await && !b.has_unsent().await);
}

async fn nothing_reaches_a_device_before_its_approval(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = waiting(&server).await;
    let before = b.user().await;
    assert!(b.sync().await.is_none());
    assert_eq!(
        b.user().await,
        before,
        "B keeps its own user while it waits"
    );
    name_on(&b, &project, None).await;

    // 画面で見たものと違うコードでは承認しない
    let pending = server_sync::pending_devices(&a.repositories, &a.store)
        .await
        .unwrap();
    assert!(
        server_sync::approve_device(&a.repositories, &a.store, &pending[0].id, "000000")
            .await
            .is_err()
    );
    server_sync::reject_device(&a.repositories, &a.store, &pending[0].id)
        .await
        .unwrap();
    assert!(b.sync().await.is_none());

    // もう一度ログインすると、同じ確認コードで頼み直す
    let code = b.confirmation_code().await;
    b.log_in(&server, "authorize").await.unwrap();
    assert_eq!(b.confirmation_code().await, code);

    // やめると、元のまま使える
    server_sync::sign_out(&b.repositories, &b.store)
        .await
        .unwrap();
    assert_eq!(b.confirmation_code().await, None);
    assert_eq!(b.user().await, before);
}

async fn the_recovery_key_lets_a_device_in(content: ContentMode) {
    let server = Server::start(content).await;
    let a = Device::new("A").await;
    let recovery = a.set_up_signing().await;
    let outcome = a.log_in(&server, "register").await.unwrap();
    assert!(matches!(outcome, LoginOutcome::Linked { new_keys: None }));
    let project = a.own_project().await.id;
    a.put_on_server(&project, true).await;
    a.sync().await;

    let b = Device::new("B").await;
    b.log_in(&server, "authorize").await.unwrap();
    let approve = async |code: &str| {
        server_sync::approve_with_recovery(&b.repositories, &b.store, code).await
    };
    assert!(approve("AAAA").await.is_err());
    assert!(approve(&recovery).await.unwrap());
    b.sync().await;
    assert!(b.project_name(&project).await.is_some());

    // A は承認に関わっていないが、鍵の一覧から B を知る
    b.rename(&project, "From B").await;
    b.sync().await;
    a.sync().await;
    a.sync().await;
    name_on(&a, &project, Some("From B")).await;
    let devices = account_facades::device_keys(&a.repositories).await.unwrap();
    assert_eq!(devices.iter().filter(|key| key.role == "device").count(), 2);
}

/// モバイルでは、ログインの後に OS がアプリへアドレスを渡す
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_logs_in_and_syncs() {
    let server = Server::start(ContentMode::Sealed).await;
    let phone = Device::new("A").await;
    let outcome = phone.log_in_on_a_phone(&server, "register").await.unwrap();
    assert!(matches!(
        outcome,
        LoginOutcome::Linked { new_keys: Some(_) }
    ));
    let project = phone.own_project().await.id;
    phone.put_on_server(&project, true).await;
    assert!(phone.sync().await.is_some());
    assert!(!phone.has_unsent().await);
}

/// 受け取り鍵を載せていない②（前の版で作った）も、復旧鍵を 1 度入力すれば取り戻せる
#[tokio::test(flavor = "multi_thread")]
async fn an_older_user_gets_receive_keys() {
    let a = Device::new("A").await;
    let recovery = a.set_up_signing().await;
    let id = a.user().await;
    let users = &a.repositories.users;
    let mut user = users.find_by_id(&id).await.unwrap().unwrap();
    user.signing_keys
        .retain(|entry| !entry.contains(r#""op":"receive""#));
    assert_eq!(user.signing_keys.len(), 2);
    users.save(&user, &id, &chrono::Utc::now()).await.unwrap();

    let server = Server::start(ContentMode::Sealed).await;
    a.log_in(&server, "register").await.unwrap();
    let project = a.own_project().await.id;
    a.put_on_server(&project, true).await;
    a.sync().await;
    let status = async || server_sync::status(&a.repositories).await.unwrap();
    assert_eq!(status().await.hides_content, Some(true));
    assert!(status().await.lacks_recovery);
    let prepare =
        async |code: &str| server_sync::prepare_recovery(&a.repositories, &a.store, code).await;
    assert!(prepare("AAAA").await.is_err());
    prepare(&recovery).await.unwrap();
    assert!(!status().await.lacks_recovery);
    drop(a);

    let b = Device::new("B").await;
    b.log_in(&server, "authorize").await.unwrap();
    let approved = server_sync::approve_with_recovery(&b.repositories, &b.store, &recovery).await;
    assert!(approved.unwrap());
    b.sync().await;
    assert!(b.project_name(&project).await.is_some());
}

async fn a_revoked_device_is_shut_out(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    b.sync().await;
    a.sync().await;
    let devices = account_facades::device_keys(&a.repositories).await.unwrap();
    let key = devices
        .iter()
        .find(|key| key.role == "device" && !key.this_device)
        .unwrap();
    account_facades::revoke_device(&a.repositories, &key.key_id)
        .await
        .unwrap();
    a.rename(&project, "After").await;
    a.sync().await;

    assert!(b.try_sync().await.is_err());
    assert_ne!(b.project_name(&project).await.as_deref(), Some("After"));
}

async fn only_chosen_projects_are_on_the_server(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    let on_server = async |device: &Device| {
        let projects = server_sync::projects(&device.repositories).await.unwrap();
        projects
            .into_iter()
            .filter(|project| project.is_on_server)
            .map(|project| project.project_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(on_server(&a).await, [project]);
    assert_eq!(
        on_server(&b).await,
        [project],
        "B learns it from the server"
    );

    // 載せるのをやめると、どの端末の手元にも残り、もう届かない
    b.put_on_server(&project, false).await;
    a.sync().await;
    assert!(on_server(&a).await.is_empty());
    a.rename(&project, "Only on A").await;
    a.sync().await;
    b.sync().await;
    let name = b.project_name(&project).await;
    assert!(name.is_some_and(|name| name != "Only on A"));

    // もう一度載せれば、また届く
    a.put_on_server(&project, true).await;
    a.sync().await;
    b.sync().await;
    name_on(&b, &project, Some("Only on A")).await;
}

async fn a_manual_project_waits_for_sync_now(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    let manual = HashSet::from([project]);
    a.rename(&project, "Later").await;
    server_sync::sync_now(&a.repositories, &a.store, &manual, false)
        .await
        .unwrap();
    assert!(a.has_unsent().await);
    server_sync::sync_now(&a.repositories, &a.store, &manual, true)
        .await
        .unwrap();
    assert!(!a.has_unsent().await);

    server_sync::sync_now(&b.repositories, &b.store, &manual, false)
        .await
        .unwrap();
    assert_ne!(b.project_name(&project).await.as_deref(), Some("Later"));
    b.sync().await;
    name_on(&b, &project, Some("Later")).await;
}

async fn a_restored_server_is_filled_up_again(content: ContentMode) {
    let mut server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    a.rename(&project, "Before").await;
    a.sync().await;
    // 受け取ってから変えないと同時の編集になり、どちらの名前が残るか決まらない
    b.sync().await;
    server.stop().await;
    server.store.renew_id().await.unwrap();
    server.resume().await;
    b.rename(&project, "After").await;
    b.sync().await;
    a.sync().await;
    name_on(&a, &project, Some("After")).await;
}

/// 端末が覚えた位置を失っても、文書が古い状態へ戻っても、足りない分が届く
async fn a_device_that_forgot_catches_up(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    for entry in fs::read_dir(b.automerge_dir().join("servers")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "json") {
            fs::remove_file(path).unwrap();
        }
    }
    a.rename(&project, "New").await;
    a.sync().await;
    let report = b.sync().await.unwrap();
    assert_eq!(report.received.quarantined_changes, 0);
    name_on(&b, &project, Some("New")).await;
}

async fn signing_out_forgets_the_token_and_logging_in_again_goes_on(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    server_sync::sign_out(&b.repositories, &b.store)
        .await
        .unwrap();
    assert!(b.store.names().iter().all(|name| !name.contains("token")));
    assert_eq!(
        server_sync::status(&b.repositories).await.unwrap(),
        Default::default()
    );
    assert!(b.sync().await.is_none());

    a.rename(&project, "Meanwhile").await;
    a.sync().await;
    let outcome = b.log_in(&server, "authorize").await.unwrap();
    assert!(matches!(outcome, LoginOutcome::Linked { new_keys: None }));
    b.sync().await;
    name_on(&b, &project, Some("Meanwhile")).await;
}

async fn a_lost_login_asks_to_log_in_again(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, _b, _project) = paired(&server).await;
    for name in a.store.names() {
        if name.contains("token") {
            a.store.write_secret(&name, b"not a token").unwrap();
        }
    }
    // アクセストークンの残っていない、起動し直した後の端末
    let restarted = Device::restart(a).await;
    assert!(matches!(
        restarted.try_sync().await,
        Err(ServerSyncError::LoginRequired)
    ));
}

async fn a_restarted_device_goes_on(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    let b = Device::restart(b).await;
    a.rename(&project, "While B was off").await;
    a.sync().await;
    b.sync().await;
    name_on(&b, &project, Some("While B was off")).await;
    b.rename(&project, "From B").await;
    b.sync().await;
    a.sync().await;
    name_on(&a, &project, Some("From B")).await;
}

async fn a_full_server_takes_the_rest_once_there_is_room(content: ContentMode) {
    let mut server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    server.stop().await;
    server.store = server.store.clone().with_storage_limit(Some(1));
    server.resume().await;
    a.rename(&project, "Too much").await;
    for _ in 0..2 {
        let report = a.sync().await.unwrap();
        assert!(report.is_full);
        assert_eq!((report.sent_items, report.refused.is_some()), (0, true));
        assert!(a.has_unsent().await);
    }

    server.stop().await;
    server.store = server.store.clone().with_storage_limit(None);
    server.resume().await;
    let report = a.sync().await.unwrap();
    assert!(!report.is_full && report.sent_items > 0);
    b.sync().await;
    name_on(&b, &project, Some("Too much")).await;
}

async fn a_deleted_account_can_start_again(content: ContentMode) {
    let server = Server::start(content).await;
    let (a, b, project) = paired(&server).await;
    let account = server.store.accounts().await.unwrap()[0].id;
    server.store.delete_account(account, false).await.unwrap();
    for device in [&a, &b] {
        let refused = device.try_sync().await;
        assert!(matches!(refused, Err(ServerSyncError::LoginRequired)));
        // 手元のものは残る
        assert!(device.project_name(&project).await.is_some());
        server_sync::sign_out(&device.repositories, &device.store)
            .await
            .unwrap();
    }

    let outcome = a.log_in(&server, "register").await.unwrap();
    assert!(matches!(outcome, LoginOutcome::Linked { new_keys: None }));
    a.put_on_server(&project, true).await;
    a.rename(&project, "Again").await;
    a.sync().await;
    let outcome = b.log_in(&server, "authorize").await.unwrap();
    assert!(matches!(outcome, LoginOutcome::Linked { new_keys: None }));
    b.sync().await;
    name_on(&b, &project, Some("Again")).await;
}
