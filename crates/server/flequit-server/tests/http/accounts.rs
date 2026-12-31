//! メールアドレスの変更と、アカウントの削除のテスト

use axum::http::StatusCode;
use flequit_infrastructure_automerge::signatures::SignedDocumentId;
use flequit_model::types::project_types::MemberRole;
use flequit_server::store::StoreError;
use flequit_sync::{ContentMode, DocumentKind, Item, SpaceId};
use sea_orm::{ConnectionTrait, Database, Statement};

use super::client::{Browser, Device, PASSWORD, Server, code_from};
use super::login_methods::open_account;
use super::support::{Person, TestDatabase, Writer, all_items, push, shared_space};
use super::{EMAIL, first_device, open_server};

const CONFIRMED: [(&str, &str); 1] = [("confirm", "yes")];

pub async fn an_email_address_changes_alone(database: &TestDatabase) {
    let server = open_server(database).await;
    let device = first_device(&server, &Person::new()).await;
    let mut other = Device::new(&server, "other");
    other.register("bob@example.com").await;
    let mut browser = Browser::new(&server);
    // ログインし直した人だけ
    let new = "ann@new.example";
    let answer = browser.submit("/account/email", &[("email", new)]).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    open_account(&mut browser, EMAIL, PASSWORD).await;
    let mut change = async |email: &str| {
        let answer = browser.submit("/account/email", &[("email", email)]).await;
        answer.status
    };
    assert_eq!(change("BOB@example.com").await, StatusCode::CONFLICT);
    assert_eq!(change("nothing").await, StatusCode::BAD_REQUEST);
    assert_eq!(change(" Ann@New.example").await, StatusCode::SEE_OTHER);

    // ログイン中の端末はそのまま。次からは新しいアドレスで入る
    assert_eq!(device.get("/v1/users/me").await.data()["email"], new);
    let mut again = Device::new(&server, "laptop");
    let fields = [("email", EMAIL), ("password", PASSWORD)];
    let refused = again.submit("/v1/auth/authorize", &fields).await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    again.log_in(new, PASSWORD).await;
    // 前のアドレスは、ほかの人が使える
    Device::new(&server, "third").register(EMAIL).await;
    server.store.close().await.unwrap();
}

/// モバイルのアプリへは、自動で戻れなくても進めるボタンのある画面を挟む
pub async fn a_phone_goes_back_with_a_button(database: &TestDatabase) {
    let server = open_server(database).await;
    let mut device = Device::new(&server, "phone");
    let mut fields = device.authorization();
    let redirect = "com.varubogu.flequit:/callback";
    fields[0].1 = redirect.into();
    fields.extend([("email", EMAIL.into()), ("password", PASSWORD.into())]);
    let fields: Vec<(&str, &str)> = fields
        .iter()
        .map(|(name, value)| (*name, &**value))
        .collect();
    let answer = server
        .submit("/v1/auth/register", "https://sync.example", &fields)
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);
    let refresh = answer.headers["refresh"].to_str().unwrap();
    let address = refresh.strip_prefix("0; url=").unwrap();
    assert!(address.starts_with(redirect), "{address}");
    let link = format!(r#"href="{}""#, address.replace('&', "&amp;"));
    assert!(answer.text.contains(&link), "{}", answer.text);

    let address = url::Url::parse(address).unwrap();
    let query: std::collections::HashMap<_, _> = address.query_pairs().into_owned().collect();
    assert_eq!(query["state"], "the state");
    device.redeem(&query["code"]).await;
    assert_eq!(device.get("/v1/users/me").await.data()["email"], EMAIL);
    server.store.close().await.unwrap();
}

/// 表の行の数
async fn rows(database: &TestDatabase, table: &str) -> i64 {
    let db = Database::connect(&database.url).await.unwrap();
    let query = format!("SELECT COUNT(*) AS n FROM {table}");
    let row = db
        .query_one_raw(Statement::from_string(db.get_database_backend(), query))
        .await
        .unwrap()
        .unwrap();
    db.close().await.unwrap();
    row.try_get("", "n").unwrap()
}

/// `person` が書いて送った荷
async fn write_to(server: &Server, person: &Person, space: SpaceId) -> Item {
    let item = Writer::new(&person.device).write("x");
    push(&server.store, person, space, &item).await;
    item
}

pub async fn deleting_an_account_leaves_nothing_behind(database: &TestDatabase) {
    let server = open_server(database).await;
    let ann = Person::new();
    let device = first_device(&server, &ann).await;
    let (space, _) = shared_space(&server.store, &ann, vec![]).await;
    write_to(&server, &ann, space).await;
    let feed = serde_json::json!({ "name": "All", "query": "", "timezone": "UTC" });
    device.post("/v1/calendar-feeds", feed).await.data();
    device
        .post("/v1/web/key", serde_json::json!({}))
        .await
        .data();
    // 一覧がまだ無い、作りかけの置き場
    let unfinished = SignedDocumentId([8; 16]);
    let (kind, mode) = (DocumentKind::Profile, ContentMode::Readable);
    server
        .store
        .create_space(&ann.principal, unfinished, kind, mode)
        .await
        .unwrap();
    server.store.create_password_reset(EMAIL).await.unwrap();

    let mut browser = Browser::new(&server);
    let answer = browser.submit("/account/delete", &CONFIRMED).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    let page = open_account(&mut browser, EMAIL, PASSWORD).await;
    assert!(page.contains(r#"action="/account/delete""#));
    // 確かめたしるしが無いか、ほかのサイトからなら消さない
    let answer = browser.submit("/account/delete", &[]).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    let answer = browser
        .submit_from("https://evil.example", "/account/delete", &CONFIRMED)
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert_eq!(device.get("/v1/users/me").await.status, StatusCode::OK);

    // ログインの途中で消えたときも、そのコードでは入れない
    let late = Device::new(&server, "late");
    let fields = [("email", EMAIL), ("password", PASSWORD)];
    let code = code_from(&late.submit("/v1/auth/authorize", &fields).await);
    let answer = browser.submit("/account/delete", &CONFIRMED).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);
    assert_eq!(late.try_redeem(&code).await.error().0, 401);
    assert_eq!(device.get("/v1/users/me").await.error().0, 401);
    let page = browser.open("/account").await;
    assert!(page.text.contains(r#"name="destination" value="account""#));
    for table in [
        "login_accounts",
        "sessions",
        "refresh_tokens",
        "one_time_tokens",
        "principals",
        "key_entries",
        "principal_keys",
        "spaces",
        "items",
        "item_bodies",
        "calendar_feeds",
        "web_keys",
    ] {
        assert_eq!(rows(database, table).await, 0, "{table}");
    }

    // 同じ②で、もう一度始められる
    let device = first_device(&server, &ann).await;
    assert!(device.is_approved().await);
    server.store.close().await.unwrap();
}

pub async fn projects_of_others_outlive_an_account(database: &TestDatabase) {
    let server = open_server(database).await;
    let store = &server.store;
    let ann = Person::new();
    first_device(&server, &ann).await;
    let bob = Person::registered(store).await;
    let cat = Person::registered(store).await;
    let editor = vec![ann.as_member(MemberRole::Editor)];
    let (joined, list) = shared_space(store, &bob, editor).await;
    let written = write_to(&server, &ann, joined).await;
    let (asked, _) = shared_space(store, &cat, vec![]).await;
    store
        .request_membership(&ann.principal, asked, "Ann")
        .await
        .unwrap();
    let (own, _) = shared_space(store, &ann, vec![bob.as_member(MemberRole::Viewer)]).await;

    // ほかの人が参加しているプロジェクトを所有している間は、本人は消せない
    let mut browser = Browser::new(&server);
    let page = open_account(&mut browser, EMAIL, PASSWORD).await;
    assert!(!page.contains(r#"action="/account/delete""#));
    let answer = browser.submit("/account/delete", &CONFIRMED).await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    let account = store.accounts_named(EMAIL).await.unwrap()[0];
    assert_eq!(store.shared_projects(account).await.unwrap(), 1);
    let refused = store.delete_account(account, false).await;
    assert!(matches!(refused, Err(StoreError::NotAllowed(_))));
    assert!(all_items(store, &ann, own).await.is_empty());

    // 管理者は消せる
    store.delete_account(account, true).await.unwrap();
    let gone = store.delete_account(account, true).await;
    assert!(matches!(gone, Err(StoreError::BadCredentials)));
    let seen: Vec<_> = store.status(&bob.principal).await.unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].space, joined);
    assert!(
        store
            .member_requests(&cat.principal, asked)
            .await
            .unwrap()
            .is_empty()
    );

    // 書いた変更は残り、後から来た端末も確かめられる
    assert_eq!(all_items(store, &bob, joined).await, [written]);
    let keys = store.key_entries_seen_by(&bob.principal, &ann.principal);
    assert_eq!(keys.await.unwrap(), ann.entries);
    // 所有者は、今までどおり一覧から外せる
    let without = bob.access(joined, Some(&list), &bob, vec![]);
    store
        .put_access(&bob.principal, &without, None)
        .await
        .unwrap();
    server.store.close().await.unwrap();
}
