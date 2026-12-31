//! ブラウザの画面のためのログインと、その承認

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::PublicKey;
use flequit_model::types::id_types::UserId;
use flequit_server::store::recovery_message;
use serde_json::Value;
use uuid::Uuid;

use super::client::Browser;
use super::login_methods::{ADD_OPTIONS, Authenticator, LOGIN_OPTIONS, open_account};
use super::*;

const PAGE: &str = "https://sync.example/app/";

/// 画面を開いたブラウザ
struct WebPage {
    browser: Browser,
    server: Server,
    access: String,
    state: Value,
}

impl WebPage {
    /// ログイン画面へ行き、`path` のフォームを `input` で送って戻ってくる
    async fn log_in(
        server: &Server,
        mut browser: Browser,
        path: &str,
        input: &[(&str, &str)],
    ) -> Self {
        let code = go_through(&mut browser, path, input).await;
        let answer = browser
            .call("/v1/web/session", json!({ "code": code }))
            .await;
        let mut page = Self {
            browser,
            server: server.clone(),
            access: String::new(),
            state: Value::Null,
        };
        page.keep(answer.data());
        page
    }

    async fn with_password(server: &Server) -> Self {
        let fields = [("email", EMAIL), ("password", PASSWORD)];
        Self::log_in(server, Browser::new(server), "/v1/auth/authorize", &fields).await
    }

    async fn with_passkey(server: &Server, key: &Authenticator) -> Self {
        let mut browser = Browser::new(server);
        let options = browser.submit(LOGIN_OPTIONS, &[]).await.data();
        let credential = key.get(&options);
        let fields = [("credential", &*credential)];
        Self::log_in(server, browser, "/v1/auth/passkey", &fields).await
    }

    fn keep(&mut self, session: Value) {
        self.access = session["access_token"].as_str().unwrap().into();
        assert!(session.get("refresh_token").is_none());
        self.state = session;
    }

    fn code(&self) -> &str {
        self.state["confirmation_code"].as_str().unwrap()
    }

    fn id(&self) -> Uuid {
        self.state["session_id"].as_str().unwrap().parse().unwrap()
    }

    async fn renew(&mut self) {
        let answer = self.browser.call("/v1/web/session/renew", json!({})).await;
        self.keep(answer.data());
    }

    async fn get(&self, path: &str) -> client::Answer {
        self.server
            .call(Method::GET, path, Some(&self.access), None)
            .await
    }

    async fn post(&self, path: &str, body: Value) -> client::Answer {
        self.server
            .call(Method::POST, path, Some(&self.access), Some(body))
            .await
    }

    async fn is_approved(&self) -> bool {
        let state = self.get("/v1/web/session").await.data();
        let reads = self.get("/v1/web/documents").await.status == StatusCode::OK;
        assert_eq!(state["is_approved"], reads);
        reads
    }
}

async fn go_through(browser: &mut Browser, path: &str, input: &[(&str, &str)]) -> String {
    let login = browser.open("/v1/web/login").await.location.unwrap();
    assert_eq!(login.path(), "/v1/auth/authorize");
    assert_eq!(browser.follow(&login).await.status, StatusCode::OK);
    let given: Vec<(String, String)> = login.query_pairs().into_owned().collect();
    let mut fields = input.to_vec();
    fields.extend(given.iter().map(|(name, value)| (&**name, &**value)));
    let answer = browser.submit(path, &fields).await;
    assert!(answer.location.as_ref().unwrap().as_str().starts_with(PAGE));
    let url = answer.location.unwrap();
    let code = url.query_pairs().find(|(name, _)| name == "code");
    code.unwrap().1.into_owned()
}

fn delegation(person: &Person, public_key: &str, by: &SecretKey) -> KeyEntry {
    let key: [u8; 32] = hex::decode(public_key).unwrap().try_into().unwrap();
    let key = PublicKey::from_bytes(&key).unwrap();
    KeyEntry::add(person.principal.user, KeyRole::Server, key, by)
}

/// サーバに、代わりに署名することを認める
async fn delegate(device: &Device, person: &Person) -> KeyEntry {
    let key = device.post("/v1/web/key", json!({})).await.data();
    let entry = delegation(person, key["public_key"].as_str().unwrap(), &person.device);
    device.add_keys(std::slice::from_ref(&entry)).await.data();
    entry
}

async fn approve(from: &Device, page: &WebPage, code: &str) -> client::Answer {
    let path = format!("/v1/web/browsers/{}/approve", page.id());
    from.post(&path, json!({ "confirmation_code": code })).await
}

pub async fn the_page_is_handed_out_with_its_policy(database: &TestDatabase) {
    let server = open_server(database).await;
    let page = server.get_page("/app/", &[]).await;
    assert_eq!(page.text, "<p>the page</p>");
    let header = |name: &str| page.headers[name].to_str().unwrap();
    assert!(header("content-security-policy").contains("connect-src 'self'"));
    assert_eq!(header("cache-control"), "no-cache");
    assert_eq!(header("x-content-type-options"), "nosniff");

    let ask = |name: &'static str, value: &str| {
        let request = axum::http::Request::get("/app/start.js").header(name, value);
        server.send(request.body(axum::body::Body::empty()).unwrap())
    };
    let script = server.get_page("/app/start.js", &[]).await;
    let tag = script.headers["etag"].to_str().unwrap();
    let same = ask("if-none-match", tag).await;
    assert_eq!((same.status, &*same.text), (StatusCode::NOT_MODIFIED, ""));
    let other = ask("if-none-match", "W/\"other\"").await;
    assert_eq!(other.text, "start()");

    let moved = server.get_page("/app", &[]).await;
    assert_eq!(moved.location.unwrap().as_str(), PAGE);
    assert_eq!(server.get_page("/app/none.js", &[]).await.status, 404);
    close(server).await;
}

pub async fn a_browser_is_approved_from_a_device(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let device = first_device(&server, &person).await;
    assert_eq!(
        device.get("/v1/web/access").await.data(),
        json!({ "key": null, "is_web_only": false })
    );
    let mut page = WebPage::with_password(&server).await;
    assert!(!page.is_approved().await);
    assert_eq!(page.state["is_delegated"], false);
    assert_eq!(page.state["root"], person.principal.root.to_hex());
    page.renew().await;

    let waiting = device.get("/v1/web/browsers").await.data();
    let waiting = waiting["browsers"].as_array().unwrap().clone();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0]["id"], page.id().to_string());
    assert_eq!(waiting[0]["confirmation_code"], page.code());
    // 待っている間は、自分もほかも承認できない
    let itself = format!("/v1/web/browsers/{}/approve", page.id());
    let refused = page.post(&itself, json!({ "confirmation_code": page.code() }));
    assert_eq!(refused.await.error(), (403, "AUTH_004".into()));
    for path in ["/v1/web/browsers", "/v1/auth/sessions", "/v1/web/access"] {
        assert_eq!(page.get(path).await.error(), (403, "AUTH_004".into()));
    }

    // 鍵を先に認める
    let early = approve(&device, &page, page.code()).await;
    assert_eq!(early.error(), (403, "AUTH_006".into()));
    delegate(&device, &person).await;
    assert!(!page.is_approved().await);
    let wrong = approve(&device, &page, "000000 000000").await;
    assert_eq!(wrong.error(), (400, "GENERAL_002".into()));
    approve(&device, &page, page.code()).await.data();
    assert!(page.is_approved().await);
    page.renew().await;
    assert_eq!(page.state["confirmation_code"], Value::Null);
    let again = approve(&device, &page, "000000 000000").await;
    assert_eq!(again.status, 404);

    // 承認されたブラウザから、次のブラウザを承認する
    let second = WebPage::with_password(&server).await;
    let path = format!("/v1/web/browsers/{}/approve", second.id());
    let body = json!({ "confirmation_code": second.code() });
    page.post(&path, body).await.data();
    assert!(second.is_approved().await);
    let sessions = page.get("/v1/auth/sessions").await.data();
    let browsers = sessions["sessions"].as_array().unwrap().iter();
    assert_eq!(browsers.filter(|s| s["is_browser"] == true).count(), 2);

    // アプリから切る。クッキーも効かなくなる
    let path = format!("/v1/auth/sessions/{}", second.id());
    device.delete(&path).await.data();
    assert_eq!(second.get("/v1/web/session").await.status, 401);
    let mut second = second;
    let ended = second.browser.call("/v1/web/session/renew", json!({}));
    assert_eq!(ended.await.status, 401);

    page.browser
        .call("/v1/web/session/end", json!({}))
        .await
        .data();
    assert_eq!(page.get("/v1/web/documents").await.status, 401);
    close(server).await;
}

pub async fn a_browser_is_approved_with_the_recovery_key(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    first_device(&server, &person).await;
    let page = WebPage::with_password(&server).await;
    let prove = |challenge: &Value, session: Uuid, by: &SecretKey| {
        let nonce: [u8; 32] = hex::decode(challenge["nonce"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        URL_SAFE_NO_PAD.encode(by.sign(&recovery_message(SERVER, session, &nonce)))
    };
    let ask = async || {
        page.post("/v1/web/recovery/challenge", json!({}))
            .await
            .data()
    };
    let send = async |challenge: &Value, signature: &str, entry: Option<KeyEntry>| {
        let entry = entry.map(|entry| to_values(&[entry])[0].clone());
        let body = json!({ "nonce": challenge["nonce"], "signature": signature, "entry": entry });
        page.post("/v1/web/recovery", body).await
    };

    let first = ask().await;
    let key = first["key"].as_str().unwrap();
    // 端末鍵では承認できない
    let answer = send(&first, &prove(&first, page.id(), &person.device), None).await;
    assert_eq!(answer.error(), (400, "GENERAL_002".into()));
    let next = ask().await;
    let elsewhere = prove(&next, Uuid::new_v4(), &person.recovery);
    assert_eq!(send(&next, &elsewhere, None).await.status, 400);
    // 鍵を認めないままでは、承認にならない
    let next = ask().await;
    let signature = prove(&next, page.id(), &person.recovery);
    let answer = send(&next, &signature, None).await;
    assert_eq!(answer.error(), (403, "AUTH_006".into()));
    // ここから端末を足すことはできない
    let next = ask().await;
    let signature = prove(&next, page.id(), &person.recovery);
    let device = KeyEntry::add(
        person.principal.user,
        KeyRole::Device,
        SecretKey::generate().public_key(),
        &person.recovery,
    );
    assert_eq!(send(&next, &signature, Some(device)).await.status, 400);
    assert!(!page.is_approved().await);

    let next = ask().await;
    assert_eq!(next["key"], key);
    let signature = prove(&next, page.id(), &person.recovery);
    let entry = delegation(&person, key, &person.recovery);
    let state = send(&next, &signature, Some(entry)).await.data();
    assert_eq!(state["is_approved"], true);
    assert!(page.is_approved().await);
    // 使った署名は、もう通らない
    let answer = send(&next, &signature, None).await;
    assert_eq!(answer.error(), (400, "GENERAL_002".into()));

    // 次のブラウザは、署名だけで足りる
    let page = WebPage::with_password(&server).await;
    let next = page.post("/v1/web/recovery/challenge", json!({}));
    let next = next.await.data();
    assert_eq!(next["key"], Value::Null);
    let signature = prove(&next, page.id(), &person.recovery);
    let body = json!({ "nonce": next["nonce"], "signature": signature });
    page.post("/v1/web/recovery", body).await.data();
    assert!(page.is_approved().await);
    close(server).await;
}

pub async fn a_browser_reaches_nothing_but_its_own_api(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let device = first_device(&server, &person).await;
    delegate(&device, &person).await;
    let mut page = WebPage::with_password(&server).await;
    approve(&device, &page, page.code()).await.data();
    assert!(page.is_approved().await);

    let forbidden = (403, "GENERAL_004".to_string());
    for path in ["/v1/users/me", "/v1/users/me/keys", "/v1/device-requests"] {
        assert_eq!(page.get(path).await.error(), forbidden, "{path}");
    }
    for (path, body) in [
        ("/v1/users/challenge", json!({})),
        ("/v1/users/me/keys", json!({ "keys": [] })),
        ("/v1/web/key", json!({})),
        ("/v1/sync/status", json!({ "keys": [] })),
    ] {
        assert_eq!(page.post(path, body).await.error(), forbidden, "{path}");
    }

    // クッキーを使う経路は、ほかのサイトから使えない
    let elsewhere = page
        .browser
        .submit_from("https://evil.example", "/v1/web/session/renew", &[])
        .await;
    assert_eq!(elsewhere.error(), forbidden);

    // 認可コードは、始めたブラウザだけが、1 度だけ換えられる。アプリの端末としても換えられない
    let fields = [("email", EMAIL), ("password", PASSWORD)];
    let mut browser = Browser::new(&server);
    let code = go_through(&mut browser, "/v1/auth/authorize", &fields).await;
    let mut other = Browser::new(&server);
    let stolen = json!({ "code": code });
    let answer = other.call("/v1/web/session", stolen.clone()).await;
    assert_eq!(answer.status, 401);
    other.open("/v1/web/login").await;
    assert_eq!(other.call("/v1/web/session", stolen).await.status, 401);
    let mut app = Device::new(&server, "laptop");
    let code = app.submit("/v1/auth/authorize", &fields).await;
    let code = json!({ "code": code_from(&code) });
    assert_eq!(browser.call("/v1/web/session", code).await.status, 401);
    let code = go_through(&mut browser, "/v1/auth/authorize", &fields).await;
    assert_eq!(app.try_redeem(&code).await.status, 401);
    app.log_in(EMAIL, PASSWORD).await;
    assert_eq!(app.get("/v1/web/session").await.error(), forbidden);
    let answer = browser.call("/v1/web/session/renew", json!({})).await;
    assert_eq!(answer.status, 401);

    // ログインし直すと、このブラウザの前のログインは終わる
    let before = page.access.clone();
    let WebPage { browser, .. } = page;
    let mut page = WebPage::log_in(&server, browser, "/v1/auth/authorize", &fields).await;
    let old = server.call(Method::GET, "/v1/web/session", Some(&before), None);
    assert_eq!(old.await.status, 401);
    page.browser.forget_cookies();
    let answer = page.browser.call("/v1/web/session/renew", json!({})).await;
    assert_eq!(answer.status, 401);
    close(server).await;
}

pub async fn a_known_passkey_approves_a_browser(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let device = first_device(&server, &person).await;
    delegate(&device, &person).await;
    // パスワードだけで足せるので、足しただけでは承認にならない
    let mut account = Browser::new(&server);
    open_account(&mut account, EMAIL, PASSWORD).await;
    let mut key = Authenticator::new();
    let options = account.submit(ADD_OPTIONS, &[]).await.data();
    let credential = key.create(&options);
    let fields = [("name", "My phone"), ("credential", &*credential)];
    account.submit("/account/passkeys", &fields).await;
    let first = WebPage::with_passkey(&server, &key).await;
    assert!(!first.is_approved().await);
    approve(&device, &first, first.code()).await.data();
    assert!(first.is_approved().await);

    let next = WebPage::with_passkey(&server, &key).await;
    assert!(next.is_approved().await);
    assert_eq!(next.state["confirmation_code"], Value::Null);
    // パスワードで入ったブラウザは、変わらず待つ
    let other = WebPage::with_password(&server).await;
    assert!(!other.is_approved().await);
    close(server).await;
}

pub async fn browsers_end_with_the_key_of_the_server(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let device = first_device(&server, &person).await;
    let user = person.principal.user;
    let public_key = |entry: &KeyEntry| match &entry.op {
        flequit_infrastructure_automerge::signatures::KeyEntryOp::Add { public_key, .. } => {
            *public_key
        }
        _ => unreachable!(),
    };
    let key = delegate(&device, &person).await;
    let page = WebPage::with_password(&server).await;
    approve(&device, &page, page.code()).await.data();

    // ほかの鍵の失効では終わらない
    let other = SecretKey::generate().public_key();
    let add = KeyEntry::add(user, KeyRole::Device, other, &person.device);
    let revoke = KeyEntry::revoke(user, other.key_id(), BTreeMap::new(), &person.device);
    device.add_keys(&[add, revoke]).await.data();
    assert!(page.is_approved().await);

    let stop = KeyEntry::revoke(
        user,
        public_key(&key).key_id(),
        BTreeMap::new(),
        &person.device,
    );
    device.add_keys(&[stop]).await.data();
    assert_eq!(page.get("/v1/web/session").await.status, 401);
    assert!(device.is_approved().await);

    // 新しい鍵で始め直せる。方式を変えると、また終わる
    assert_ne!(delegate(&device, &person).await, key);
    let page = WebPage::with_password(&server).await;
    approve(&device, &page, page.code()).await.data();
    assert!(page.is_approved().await);
    server
        .store
        .set_content_target(ContentMode::Sealed)
        .await
        .unwrap();
    assert_eq!(page.get("/v1/web/session").await.status, 401);
    let mut browser = Browser::new(&server);
    for answer in [
        browser.open("/v1/web/login").await,
        browser.call("/v1/web/session/renew", json!({})).await,
    ] {
        assert_eq!(answer.error(), (409, "SYNC_005".into()));
    }
    close(server).await;
}

/// パスキーを足したアカウント。②はまだ無い
async fn account_with_passkey(server: &Server, email: &str) -> Authenticator {
    Device::new(server, "nowhere").register(email).await;
    let mut account = Browser::new(server);
    open_account(&mut account, email, PASSWORD).await;
    let mut key = Authenticator::new();
    let options = account.submit(ADD_OPTIONS, &[]).await.data();
    let credential = key.create(&options);
    let fields = [("name", "My phone"), ("credential", &*credential)];
    account.submit("/account/passkeys", &fields).await;
    key
}

/// 復旧鍵を作ったブラウザが送るもの
fn starting(page: &WebPage, challenge: &Value, user: UserId, recovery: &SecretKey) -> Value {
    let nonce = hex::decode(challenge["nonce"].as_str().unwrap()).unwrap();
    let message = recovery_message(SERVER, page.id(), &nonce.try_into().unwrap());
    let key: [u8; 32] = hex::decode(challenge["key"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let key = PublicKey::from_bytes(&key).unwrap();
    let entries = to_values(&[
        KeyEntry::root(user, recovery),
        KeyEntry::add(user, KeyRole::Server, key, recovery),
    ]);
    json!({
        "nonce": challenge["nonce"],
        "signature": URL_SAFE_NO_PAD.encode(recovery.sign(&message)),
        "display_name": " Ann ",
        "root": entries[0],
        "entry": entries[1],
    })
}

const CHALLENGE: &str = "/v1/web/start/challenge";
const START: &str = "/v1/web/start";

pub async fn starting_takes_more_than_a_password(database: &TestDatabase) {
    let server = open_server(database).await;
    let key = account_with_passkey(&server, EMAIL).await;
    // 足しただけでは足りず、それで入っていること
    let page = WebPage::with_password(&server).await;
    assert_eq!(page.state["can_start"], false);
    let refused = page.post(CHALLENGE, json!({})).await;
    assert_eq!(refused.error(), (403, "GENERAL_004".into()));

    let trusted = WebPage::with_passkey(&server, &key).await;
    assert_eq!(trusted.state["can_start"], true);
    assert_eq!(trusted.state["user_id"], Value::Null);
    let challenge = trusted.post(CHALLENGE, json!({})).await.data();
    let recovery = SecretKey::generate();
    let user = UserId::new();
    let body = starting(&page, &challenge, user, &recovery);
    let refused = page.post(START, body).await;
    assert_eq!(refused.error(), (403, "GENERAL_004".into()));
    // アプリのログインからは始められない
    let mut app = Device::new(&server, "laptop");
    app.log_in(EMAIL, PASSWORD).await;
    assert_eq!(app.post(CHALLENGE, json!({})).await.status, 403);
    assert!(!trusted.is_approved().await);
    close(server).await;
}

pub async fn somebody_starts_without_the_app(database: &TestDatabase) {
    let server = open_server(database).await;
    let key = account_with_passkey(&server, EMAIL).await;
    let page = WebPage::with_passkey(&server, &key).await;
    let ask = async |page: &WebPage| page.post(CHALLENGE, json!({})).await.data();
    let recovery = SecretKey::generate();
    let user = UserId::new();
    let invalid = (400, "GENERAL_002".to_string());

    // 渡した値は、別のブラウザでは使えない
    let other = WebPage::with_passkey(&server, &key).await;
    let given = ask(&other).await;
    let answer = page.post(START, starting(&page, &given, user, &recovery));
    assert_eq!(answer.await.error(), invalid);
    // 別のブラウザのための署名も通らない
    let challenge = ask(&page).await;
    let answer = page.post(START, starting(&other, &challenge, user, &recovery));
    assert_eq!(answer.await.error(), invalid);
    // 復旧鍵を持っていなければ、ほかの人の起点は名乗れない
    let challenge = ask(&page).await;
    let mut body = starting(&page, &challenge, user, &recovery);
    let stranger = starting(&page, &challenge, user, &SecretKey::generate());
    body["signature"] = stranger["signature"].clone();
    assert_eq!(page.post(START, body).await.error(), invalid);
    // 認めてもらうのは、サーバが今作った鍵だけ
    let challenge = ask(&page).await;
    let mut body = starting(&page, &challenge, user, &recovery);
    let added = SecretKey::generate().public_key();
    for role in [KeyRole::Server, KeyRole::Device] {
        body["entry"] = to_values(&[KeyEntry::add(user, role, added, &recovery)])[0].clone();
        let challenge = ask(&page).await;
        let fresh = starting(&page, &challenge, user, &recovery);
        body["nonce"] = fresh["nonce"].clone();
        body["signature"] = fresh["signature"].clone();
        assert_eq!(page.post(START, body.clone()).await.error(), invalid);
    }
    // 名前は要る
    let challenge = ask(&page).await;
    for name in [" ".to_string(), "x".repeat(101)] {
        let mut body = starting(&page, &challenge, user, &recovery);
        body["display_name"] = json!(name);
        assert_eq!(page.post(START, body).await.status, 400);
    }
    assert!(!page.is_approved().await);
    let state = page.get("/v1/web/session").await.data();
    assert_eq!(state["user_id"], Value::Null, "nothing is left behind");

    // 断られた後も始められる
    let body = starting(&page, &challenge, user, &recovery);
    let state = page.post(START, body.clone()).await.data();
    assert_eq!(state["is_approved"], true);
    assert_eq!(state["is_delegated"], true);
    assert_eq!(state["user_id"], user.to_string());
    let root = recovery.public_key().key_id().to_hex();
    assert_eq!(state["root"], root);
    assert!(page.is_approved().await);
    assert_eq!(page.get("/v1/web/access").await.data()["is_web_only"], true);
    let documents = page.get("/v1/web/documents").await.data();
    assert_eq!(documents["documents"].as_array().unwrap().len(), 2);
    let profile = page.get(&format!("/v1/web/profiles/{user}")).await;
    assert!(profile.text.contains("\"display_name\":\"Ann\""));
    assert!(!profile.text.contains(EMAIL), "others see the profile");

    // 1 度だけ。待っていた別のブラウザも、もう始められない
    assert_eq!(page.post(START, body).await.status, 403);
    let body = starting(&other, &given, UserId::new(), &SecretKey::generate());
    assert_eq!(other.post(START, body).await.status, 403);
    // 使ったパスキーは、次のブラウザの承認になる
    assert!(
        WebPage::with_passkey(&server, &key)
            .await
            .is_approved()
            .await
    );

    // ほかの人のアカウントは、すでにいる②にはなれない
    let elsewhere = "elsewhere@example.com";
    let second = account_with_passkey(&server, elsewhere).await;
    let page = WebPage::with_passkey(&server, &second).await;
    let challenge = ask(&page).await;
    let body = starting(&page, &challenge, user, &recovery);
    let taken = (409, "AUTH_005".to_string());
    assert_eq!(page.post(START, body).await.error(), taken);
    close(server).await;
}
