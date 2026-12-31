//! 更新の通知（`docs/ja/develop/design/data/server-events.md`「確かめること」）

use std::collections::BTreeMap;

use axum::http::{StatusCode, header};
use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyRole};
use flequit_model::types::project_types::MemberRole;
use flequit_server::config::Registration;
use flequit_sync::api::WireItem;
use serde_json::json;

use super::client::{Device, Server};
use super::support::{Person, TestDatabase, Writer, shared_space};
use super::{approved_device, close, first_device, open_server, second_device};

/// 別の②で登録した人の端末
async fn guest_device(server: &Server, person: &Person, email: &str) -> Device {
    let mut device = Device::new(server, "phone");
    device.register(email).await;
    device
        .link(&person.device, person.principal, &person.entries)
        .await
        .data();
    device
}

pub async fn changes_reach_everyone_who_reads_them(database: &TestDatabase) {
    let server = open_server(database).await;
    let (ann, bob, eve) = (Person::new(), Person::new(), Person::new());
    let first = first_device(&server, &ann).await;
    let second = approved_device(&server, &first, &ann).await;
    let theirs = guest_device(&server, &bob, "bob@example.com").await;
    let stranger = guest_device(&server, &eve, "eve@example.com").await;
    let members = vec![bob.as_member(MemberRole::Editor)];
    let (space, access) = shared_space(&server.store, &ann, members).await;
    let mut writer = Writer::new(&ann.device);
    let path = format!("/v1/spaces/{}", space.0);
    let push = async |item: &WireItem| {
        first
            .post(&format!("{path}/items"), json!({ "items": [item] }))
            .await
            .data()
    };

    let mut writing = first.listen().await;
    let mut other = second.listen().await;
    let mut reader = theirs.listen().await;
    let mut outsider = stranger.listen().await;
    let item = WireItem::new(&writer.write("one"));
    push(&item).await;
    other.hears().await;
    reader.hears().await;

    // すでにある荷では、何も変わらない
    push(&item).await;
    other.hears_nothing().await;

    // 外された人は、外れたことだけを知る
    let list = ann.access(space, Some(&access), &ann, Vec::new());
    let list: serde_json::Value = serde_json::from_str(&list.to_json()).unwrap();
    first
        .post(&format!("{path}/access"), json!({ "list": list }))
        .await
        .data();
    other.hears().await;
    reader.hears().await;
    push(&WireItem::new(&writer.write("two"))).await;
    other.hears().await;
    reader.hears_nothing().await;

    first.delete(&path).await.data();
    other.hears().await;
    outsider.hears_nothing().await;
    writing.hears_nothing().await;
    close(server).await;
}

pub async fn people_hear_of_requests(database: &TestDatabase) {
    let server = open_server(database).await;
    let (ann, bob) = (Person::new(), Person::new());
    let first = first_device(&server, &ann).await;
    let theirs = guest_device(&server, &bob, "bob@example.com").await;
    let (space, _) = shared_space(&server.store, &ann, Vec::new()).await;
    let mut owner = first.listen().await;
    let mut asking = theirs.listen().await;

    let requests = format!("/v1/spaces/{}/member-requests", space.0);
    theirs
        .post(&requests, json!({ "display_name": "Bob" }))
        .await
        .data();
    owner.hears().await;
    asking.hears_nothing().await;
    let root = bob.principal.root.to_hex();
    first
        .delete(&format!("{requests}/{}/{root}", bob.principal.user))
        .await
        .data();
    asking.hears().await;

    // 端末の承認の依頼
    let (laptop, key) = second_device(&server, &ann).await;
    laptop.ask_for_approval(ann.principal, &key).await.data();
    owner.hears().await;
    asking.hears_nothing().await;
    close(server).await;
}

pub async fn a_connection_ends_with_its_login_or_approval(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let user = person.principal.user;
    let first = first_device(&server, &person).await;
    let (second, key) = second_device(&server, &person).await;

    // 待っている端末は、承認されたらつなぎ直す
    let waiting = second.listen().await;
    let approval = KeyEntry::add(user, KeyRole::Device, key.public_key(), &person.device);
    first.add_keys(&[approval]).await.data();
    waiting.ends().await;

    // 失効した端末が開いていたものは閉じる。つなぎ直しても、置き場のことは知らされない
    let approved = second.listen().await;
    let revocation = KeyEntry::revoke(user, key.key_id(), BTreeMap::new(), &person.device);
    first.add_keys(&[revocation]).await.data();
    approved.ends().await;
    let mut revoked = second.listen().await;
    let (space, _) = shared_space(&server.store, &person, Vec::new()).await;
    let mut own = first.listen().await;
    let item = Writer::new(&person.device).write("one");
    server
        .store
        .push_items(&person.principal, space, &[item])
        .await
        .unwrap();
    own.hears().await;
    revoked.hears_nothing().await;

    // 新しくつなぐと、前のものは閉じる
    let again = second.listen().await;
    revoked.ends().await;
    let revoke = json!({ "refresh_token": second.refresh });
    second.post("/v1/auth/revoke", revoke).await.data();
    again.ends().await;
    let refused = second.try_listen().await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    close(server).await;
}

pub async fn a_change_reaches_devices_on_another_server(database: &TestDatabase) {
    let server = open_server(database).await;
    // SQLite ではサーバは 1 台だけなので、同じ保存を使う
    let store = match database.url.starts_with("postgres") {
        true => database.store().await,
        false => server.store.clone(),
    };
    let elsewhere = Server::new(store, Registration::Open).await;
    let person = Person::new();
    let first = first_device(&server, &person).await;
    let mut second = approved_device(&server, &first, &person).await;
    let (space, _) = shared_space(&server.store, &person, Vec::new()).await;
    second.server = elsewhere.clone();

    let mut other = second.listen().await;
    let mut writing = first.listen().await;
    let item = WireItem::new(&Writer::new(&person.device).write("one"));
    first
        .post(
            &format!("/v1/spaces/{}/items", space.0),
            json!({ "items": [item] }),
        )
        .await
        .data();
    other.hears().await;
    writing.hears_nothing().await;
    close(elsewhere).await;
    close(server).await;
}

pub async fn a_stopping_server_lets_go(database: &TestDatabase) {
    let server = open_server(database).await;
    let device = first_device(&server, &Person::new()).await;
    let open = device.listen().await;
    server.store.stop_notices();
    open.ends().await;
    let refused = device.try_listen().await;
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(refused.headers()[header::RETRY_AFTER], "300");
    close(server).await;
}
