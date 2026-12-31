//! ブラウザのための API の入口のテスト。中身は `flequit-sync-tests` で、本物の端末と合わせて確かめる

use flequit_server::config::LoginSettings;

use super::client::page;
use uuid::Uuid;

use super::*;

const READS: [&str; 3] = [
    "/v1/web/documents",
    "/v1/web/preferences",
    "/v1/web/requests",
];

/// どこにも無い置き場の招待コードの中身
fn stray_invite() -> serde_json::Value {
    json!({
        "space_id": Uuid::new_v4(),
        "project_id": Uuid::new_v4(),
        "owner_id": Uuid::new_v4(),
        "owner_root": "ab".repeat(32),
        "display_name": "Bob",
    })
}

fn empty_write() -> serde_json::Value {
    json!({ "id": Uuid::new_v4(), "writes": [] })
}

pub async fn a_browser_api_needs_an_approved_login(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let first = first_device(&server, &person).await;
    let (second, _) = second_device(&server, &person).await;

    for path in READS {
        assert_eq!(second.get(path).await.error(), (403, "AUTH_004".into()));
        let nobody = server.call(Method::GET, path, None, None).await;
        assert_eq!(nobody.error(), (401, "AUTH_001".into()));
    }
    for (path, body) in [
        ("/v1/web/key", json!({})),
        ("/v1/web/writes", empty_write()),
        ("/v1/web/joins", stray_invite()),
        ("/v1/web/settle", json!({})),
    ] {
        let refused = second.post(path, body).await;
        assert_eq!(refused.error(), (403, "AUTH_004".into()));
    }

    let list = first.get("/v1/web/documents").await.data();
    let nothing = json!({
        "documents": [],
        "is_preparing": false,
        "has_unreadable": false,
        "is_unsettled": false,
    });
    assert_eq!(list, nothing);
    let not_there = format!("/v1/web/projects/{}", Uuid::new_v4());
    for path in ["/v1/web/preferences", &not_there] {
        assert_eq!(first.get(path).await.status, 404);
    }

    // 無い置き場への参加も、見えないプロジェクトからの退出も、同じように断る
    let leave = format!("{not_there}/leave");
    for (path, body) in [
        ("/v1/web/joins", stray_invite()),
        (leave.as_str(), json!({})),
    ] {
        assert_eq!(first.post(path, body).await.status, 404, "{path}");
    }
    assert_eq!(first.post("/v1/web/settle", json!({})).await.status, 200);

    let asked = first.get("/v1/web/requests").await.data();
    assert_eq!(asked, json!({ "requests": [] }));
    let request = format!(
        "{not_there}/requests/{}/{}",
        Uuid::new_v4(),
        "ab".repeat(32)
    );
    assert_eq!(first.delete(&request).await.status, 404);

    let key = first.post("/v1/web/key", json!({})).await.data();
    assert_eq!(key["is_approved"], false);
    let public_key: [u8; 32] = hex::decode(key["public_key"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let approval = KeyEntry::add(
        person.principal.user,
        KeyRole::Server,
        flequit_infrastructure_automerge::signatures::PublicKey::from_bytes(&public_key).unwrap(),
        &person.device,
    );
    first.add_keys(&[approval]).await.data();
    let approved = first.post("/v1/web/key", json!({})).await.data();
    assert_eq!(approved["public_key"], key["public_key"]);
    assert_eq!(approved["is_approved"], true);
    // 鍵を認めても、認めていない端末は入れない
    assert_eq!(second.get(READS[0]).await.error(), (403, "AUTH_004".into()));

    let written = first.post("/v1/web/writes", empty_write()).await.data();
    assert_eq!(written, json!({ "versions": [] }));
    let malformed = json!({
        "id": Uuid::new_v4(),
        "writes": [{ "base": [], "kind": "project", "project_id": Uuid::new_v4(), "edits": [{ "op": "burn" }] }],
    });
    let refused = first.post("/v1/web/writes", malformed).await;
    assert!(refused.status.is_client_error(), "{}", refused.text);
    close(server).await;
}

pub async fn the_browser_api_is_there_only_when_asked_for(database: &TestDatabase) {
    let store = database.store().await;
    store
        .set_content_target(ContentMode::Readable)
        .await
        .unwrap();
    let login = LoginSettings::passwords(Registration::Open);
    let server = Server::with_web(store, login, None).await;
    let person = Person::new();
    let device = first_device(&server, &person).await;
    for path in READS {
        assert_eq!(device.get(path).await.status, 404);
    }
    assert_eq!(device.post("/v1/web/key", json!({})).await.status, 404);
    for path in ["/app/", "/v1/web/login"] {
        assert_eq!(server.get_page(path, &[]).await.status, 404);
    }

    // 中身を読めないサーバでは、有効にしても使えない
    server
        .store
        .set_content_target(ContentMode::Sealed)
        .await
        .unwrap();
    let login = LoginSettings::passwords(Registration::Open);
    let sealed = Server::with_web(server.store.clone(), login, Some(page())).await;
    let answer = sealed
        .call(Method::GET, READS[0], Some(&device.access), None)
        .await;
    // トークンの鍵はデータベースにあるので、作り直したサーバでも通る
    assert_eq!(answer.error(), (409, "SYNC_005".into()));
    close(server).await;
}
