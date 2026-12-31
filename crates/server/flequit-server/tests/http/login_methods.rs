//! 外部の ID プロバイダ、パスキー、アカウントのページのテスト

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use flequit_infrastructure_automerge::signatures::SecretKey;
use flequit_server::config::{LoginSettings, Registration};
use flequit_server::providers::{ClientSecret, Provider, ProviderKind};
use flequit_server::store::{Store, UsableMethods};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use url::Url;

use super::client::{Browser, Device, PASSWORD, Server, code_from};
use super::support::{Person, TestDatabase};
use super::{EMAIL, first_device};

const CLIENT: &str = "flequit";
const SECRET: &str = "a secret: with signs";

/// ID プロバイダで選んだ、ログインする人
#[derive(Clone)]
struct Someone {
    id: u64,
    email: &'static str,
}

const ANN: Someone = Someone {
    id: 1,
    email: EMAIL,
};
const BOB: Someone = Someone {
    id: 2,
    email: "bob@example.com",
};

/// 渡したコードに結び付いたもの
struct Issued {
    who: Someone,
    query: HashMap<String, String>,
    /// ID トークンのうち、本来と違うものにする項目
    lies: Value,
}

/// OpenID Connect と GitHub の両方の役をする、テスト用の ID プロバイダ
struct Provided {
    url: String,
    codes: Mutex<HashMap<String, Issued>>,
}

impl Provided {
    async fn start() -> Arc<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let provided = Arc::new(Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            codes: Mutex::default(),
        });
        let router = Router::new()
            .route("/.well-known/openid-configuration", get(metadata))
            .route("/token", post(id_token))
            .route("/login/oauth/access_token", post(access_token))
            .route("/user", get(user))
            .with_state(Arc::clone(&provided));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        provided
    }

    fn oidc(&self) -> Provider {
        self.provider(
            "corp",
            ProviderKind::Oidc {
                issuer: self.url.clone(),
            },
        )
    }

    fn github(&self) -> Provider {
        // OpenID Connect の方とは別の発行者にする
        let url = Url::parse(&self.url.replace("127.0.0.1", "localhost")).unwrap();
        self.provider(
            "github",
            ProviderKind::GitHub {
                web: url.clone(),
                api: url,
            },
        )
    }

    fn provider(&self, name: &str, kind: ProviderKind) -> Provider {
        Provider {
            name: name.into(),
            label: name.to_uppercase(),
            kind,
            client_id: CLIENT.into(),
            client_secret: ClientSecret::new(SECRET),
            is_open: false,
        }
    }

    /// ログインを終えたブラウザが戻る先
    fn log_in(&self, departure: &Url, who: &Someone, lies: Value) -> Url {
        let query: HashMap<String, String> = departure.query_pairs().into_owned().collect();
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], CLIENT);
        assert_eq!(query["code_challenge_method"], "S256");
        let mut back = Url::parse(&query["redirect_uri"]).unwrap();
        let mut codes = self.codes.lock().unwrap();
        let code = format!("code {}", codes.len());
        back.query_pairs_mut()
            .append_pair("code", &code)
            .append_pair("state", &query["state"]);
        let who = who.clone();
        codes.insert(code, Issued { who, query, lies });
        back
    }

    /// コードを引き換える要求が正しければ、結び付いたもの
    fn redeem(&self, form: &HashMap<String, String>) -> Option<Issued> {
        let issued = self.codes.lock().unwrap().remove(&form["code"])?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"]));
        let is_right = form["grant_type"] == "authorization_code"
            && issued.query["code_challenge"] == challenge
            && issued.query["redirect_uri"] == form["redirect_uri"];
        is_right.then_some(issued)
    }
}

type Form1 = Form<HashMap<String, String>>;

async fn metadata(State(provided): State<Arc<Provided>>) -> Json<Value> {
    let url = &provided.url;
    Json(json!({
        "issuer": url,
        "authorization_endpoint": format!("{url}/authorize?tenant=1"),
        "token_endpoint": format!("{url}/token"),
    }))
}

async fn id_token(
    State(provided): State<Arc<Provided>>,
    headers: HeaderMap,
    Form(form): Form1,
) -> (StatusCode, Json<Value>) {
    let expected = format!(
        "Basic {}",
        STANDARD.encode(format!("{CLIENT}:a+secret%3A+with+signs"))
    );
    assert_eq!(headers[header::AUTHORIZATION], expected);
    let Some(issued) = provided.redeem(&form) else {
        let error = json!({ "error": "invalid_grant" });
        return (StatusCode::BAD_REQUEST, Json(error));
    };
    let mut claims = json!({
        "iss": provided.url,
        "sub": issued.who.id.to_string(),
        "aud": CLIENT,
        "exp": 4_000_000_000u64,
        "nonce": issued.query["nonce"],
        "email": issued.who.email,
    });
    for (name, value) in issued.lies.as_object().unwrap() {
        claims[name] = value.clone();
    }
    let token = format!("e30.{}.c2ln", URL_SAFE_NO_PAD.encode(claims.to_string()));
    (StatusCode::OK, Json(json!({ "id_token": token })))
}

/// GitHub は、失敗も 200 で返す
async fn access_token(State(provided): State<Arc<Provided>>, Form(form): Form1) -> Json<Value> {
    assert_eq!(
        (&*form["client_id"], &*form["client_secret"]),
        (CLIENT, SECRET)
    );
    Json(match provided.redeem(&form) {
        Some(issued) => json!({ "access_token": format!("token of {}", issued.who.id) }),
        None => json!({ "error": "bad_verification_code" }),
    })
}

async fn user(headers: HeaderMap) -> Json<Value> {
    let token = headers[header::AUTHORIZATION].to_str().unwrap();
    let id: u64 = token
        .strip_prefix("Bearer token of ")
        .unwrap()
        .parse()
        .unwrap();
    Json(json!({ "id": id, "login": format!("octocat-{id}") }))
}

async fn server(store: Store, registration: Registration, providers: Vec<Provider>) -> Server {
    let login = LoginSettings {
        providers,
        ..LoginSettings::passwords(registration)
    };
    Server::with_login(store, login).await
}

fn nothing() -> Value {
    json!({})
}

/// 画面の隠し項目
fn hidden(page: &str, name: &str) -> String {
    let (_, rest) = page
        .split_once(&format!(r#"name="{name}" value=""#))
        .unwrap_or_else(|| panic!("no {name}: {page}"));
    rest.split('"').next().unwrap().into()
}

/// `provider` でログインして、戻ってきた所の応答
async fn come_back(
    provided: &Provided,
    browser: &mut Browser,
    device: &Device,
    provider: &str,
    who: &Someone,
) -> super::client::Answer {
    let path = format!("/v1/auth/external/{provider}");
    let left = browser.submit_for(device, &path, &[]).await;
    assert_eq!(left.status, StatusCode::SEE_OTHER, "{}", left.text);
    let back = provided.log_in(&left.location.unwrap(), who, nothing());
    browser.follow(&back).await
}

pub async fn people_register_and_log_in_with_a_provider(database: &TestDatabase) {
    let provided = Provided::start().await;
    let providers = vec![provided.oidc(), provided.github()];
    let server = server(database.store().await, Registration::Open, providers).await;
    // 同じメールアドレスの人が、パスワードで先に登録している
    let person = Person::new();
    let first = first_device(&server, &person).await;

    for (provider, name) in [("corp", EMAIL), ("github", "octocat-1")] {
        let mut browser = Browser::new(&server);
        let mut device = Device::new(&server, "laptop");
        let page = come_back(&provided, &mut browser, &device, provider, &ANN).await;
        // 黙って作ることも、同じアドレスのアカウントに入れることもしない
        assert_eq!(page.status, StatusCode::OK, "{}", page.text);
        assert!(page.location.is_none());
        assert!(page.text.contains(name), "{}", page.text);
        let newcomer = hidden(&page.text, "newcomer");
        let fields = [("newcomer", &*newcomer)];
        let stranger = Browser::new(&server)
            .submit("/v1/auth/external-register", &fields)
            .await;
        assert_eq!(stranger.status, StatusCode::BAD_REQUEST);
        let made = browser.submit("/v1/auth/external-register", &fields).await;
        device.redeem(&code_from(&made)).await;
        let me = device.get("/v1/users/me").await.data();
        assert_eq!(me["user_id"], Value::Null, "another account");
        assert_eq!(me["email"], name);
        let twice = browser.submit("/v1/auth/external-register", &fields).await;
        assert_eq!(twice.status, StatusCode::UNAUTHORIZED);

        // 次からは、そのまま入る
        let person = Person::new();
        device
            .link(&person.device, person.principal, &person.entries)
            .await
            .data();
        let mut second = Device::new(&server, "phone");
        let back = come_back(&provided, &mut browser, &second, provider, &ANN).await;
        second.redeem(&code_from(&back)).await;
        let me = second.get("/v1/users/me").await.data();
        assert_eq!(me["user_id"], person.principal.user.to_string());
        // ログインできることと、読めることは別
        let key = SecretKey::generate();
        let linked = second.link(&key, person.principal, &[]).await.data();
        assert_eq!(linked["is_approved"], false);
        let refused = second.post("/v1/sync/status", json!({})).await;
        assert_eq!(refused.error(), (403, "AUTH_004".into()));
    }
    assert_eq!(first.get("/v1/users/me").await.data()["email"], EMAIL);
    server.store.close().await.unwrap();
}

pub async fn a_login_that_does_not_fit_is_refused(database: &TestDatabase) {
    let provided = Provided::start().await;
    let providers = vec![provided.oidc(), provided.github()];
    let server = server(database.store().await, Registration::Open, providers).await;
    let device = Device::new(&server, "laptop");
    let mut browser = Browser::new(&server);
    let start = "/v1/auth/external/corp";

    for lies in [
        json!({ "nonce": "another" }),
        json!({ "iss": "https://evil.example" }),
        json!({ "aud": "another" }),
        json!({ "exp": 1 }),
    ] {
        let left = browser.submit_for(&device, start, &[]).await;
        let back = provided.log_in(&left.location.unwrap(), &ANN, lies.clone());
        let page = browser.follow(&back).await;
        assert_eq!(page.status, StatusCode::UNAUTHORIZED, "{lies}");
        assert!(page.location.is_none());
    }

    // 別のブラウザで始めたログイン。クッキーの無いものと、違うもの
    let mut other = Browser::new(&server);
    for _ in 0..2 {
        let left = browser.submit_for(&device, start, &[]).await;
        let back = provided.log_in(&left.location.unwrap(), &ANN, nothing());
        let page = other.follow(&back).await;
        assert_eq!(page.status, StatusCode::BAD_REQUEST);
        other.submit_for(&device, start, &[]).await;
    }

    // ほかのプロバイダへ戻ってきた、名乗る発行者が違う、2 度目、でたらめ
    let left = browser.submit_for(&device, start, &[]).await;
    let back = provided.log_in(&left.location.unwrap(), &ANN, nothing());
    let mut mixed = back.clone();
    mixed.set_path("/v1/auth/callback/github");
    let page = browser.follow(&mixed).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    assert_eq!(browser.follow(&back).await.status, StatusCode::BAD_REQUEST);
    let left = browser.submit_for(&device, start, &[]).await;
    let mut back = provided.log_in(&left.location.unwrap(), &ANN, nothing());
    back.query_pairs_mut()
        .append_pair("iss", "https://evil.example");
    let page = browser.follow(&back).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
    let page = browser.open("/v1/auth/callback/corp?state=x&code=y").await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);

    // 本人がやめた
    let left = browser.submit_for(&device, start, &[]).await;
    let state = left.location.unwrap();
    let state = state.query_pairs().find(|(name, _)| name == "state");
    let state = state.unwrap().1.into_owned();
    let path = format!("/v1/auth/callback/corp?state={state}&error=access_denied");
    let page = browser.open(&path).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
    // 元のログインを続けられる
    assert_eq!(hidden(&page.text, "device_id"), device.id.to_string());

    // 知らないプロバイダ、ほかのサイトからの送信、アプリの値の無いもの
    let unknown = browser
        .submit_for(&device, "/v1/auth/external/x", &[])
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    let fields = [("destination", "account")];
    let foreign = browser.submit_from("https://evil.example", start, &fields);
    assert_eq!(foreign.await.status, StatusCode::BAD_REQUEST);
    let empty = browser.submit(start, &[]).await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);
    assert!(server.store.accounts().await.unwrap().is_empty());
    server.store.close().await.unwrap();
}

pub async fn providers_follow_the_registration_setting(database: &TestDatabase) {
    let provided = Provided::start().await;
    let store = database.store().await;
    let providers = vec![
        provided.oidc(),
        Provider {
            is_open: true,
            ..provided.github()
        },
    ];

    let closed = server(store.clone(), Registration::Closed, providers.clone()).await;
    let device = Device::new(&closed, "laptop");
    let mut browser = Browser::new(&closed);
    let page = come_back(&provided, &mut browser, &device, "corp", &ANN).await;
    assert_eq!(page.status, StatusCode::FORBIDDEN);
    assert!(!page.text.contains("newcomer"));
    assert!(store.accounts().await.unwrap().is_empty());
    // だれでも登録できるとしたプロバイダ
    let page = come_back(&provided, &mut browser, &device, "github", &ANN).await;
    let newcomer = hidden(&page.text, "newcomer");
    let fields = [("newcomer", &*newcomer)];
    code_from(&browser.submit("/v1/auth/external-register", &fields).await);

    let invited = server(store.clone(), Registration::Invite, providers).await;
    let mut browser = Browser::new(&invited);
    let page = come_back(&provided, &mut browser, &device, "corp", &BOB).await;
    let newcomer = hidden(&page.text, "newcomer");
    for wrong in [vec![], vec![("invite", "wrong")]] {
        let fields = [vec![("newcomer", &*newcomer)], wrong].concat();
        let refused = browser.submit("/v1/auth/external-register", &fields).await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(store.accounts().await.unwrap().len(), 1);
    // 招待コードを間違えても、ログインからやり直さなくてよい
    let invite = store.create_invite().await.unwrap();
    let fields = [("newcomer", &*newcomer), ("invite", &*invite)];
    code_from(&browser.submit("/v1/auth/external-register", &fields).await);
    assert_eq!(store.accounts().await.unwrap().len(), 2);
    store.close().await.unwrap();
}

/// アカウントのページを、パスワードで開く
pub async fn open_account(browser: &mut Browser, email: &str, password: &str) -> String {
    let fields = [
        ("destination", "account"),
        ("email", email),
        ("password", password),
    ];
    let answer = browser.submit("/v1/auth/authorize", &fields).await;
    let place = answer.location.unwrap_or_else(|| panic!("{}", answer.text));
    assert_eq!(place.path(), "/account");
    browser.follow(&place).await.text
}

/// `label` の付いた行を外すボタンの送り先
fn removal(page: &str, label: &str) -> String {
    let row = page
        .split("<li>")
        .find(|row| row.contains(&format!("<span>{label}")))
        .unwrap_or_else(|| panic!("no {label}: {page}"));
    let (_, rest) = row.split_once("action=\"").unwrap();
    rest.split('"').next().unwrap().into()
}

pub async fn ways_to_log_in_come_and_go(database: &TestDatabase) {
    let provided = Provided::start().await;
    let providers = vec![provided.oidc()];
    let server = server(database.store().await, Registration::Open, providers).await;
    let mut device = Device::new(&server, "desktop");
    device.register(EMAIL).await;
    let mut other = Device::new(&server, "other");
    other.register("bob@example.com").await;

    let mut browser = Browser::new(&server);
    // 開くには、ログインし直す
    let page = browser.open("/account").await;
    assert!(page.text.contains(r#"name="destination" value="account""#));
    let page = browser.submit("/account/password/remove", &[]).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
    let page = open_account(&mut browser, EMAIL, PASSWORD).await;
    assert!(page.contains(EMAIL));

    // 最後の 1 つは外せない
    let page = browser.submit("/account/password/remove", &[]).await;
    assert_eq!(page.status, StatusCode::CONFLICT);
    let foreign = browser
        .submit_from("https://evil.example", "/account/providers/corp", &[])
        .await;
    assert_eq!(foreign.status, StatusCode::BAD_REQUEST);
    let left = browser.submit("/account/providers/corp", &[]).await;
    let departure = left.location.unwrap();
    // IdP にも、ログインし直してもらう
    assert!(departure.query_pairs().any(|(name, _)| name == "max_age"));
    let back = provided.log_in(&departure, &ANN, nothing());
    let page = browser.follow(&back).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text);
    let google = removal(&page.text, "CORP");

    // ほかのアカウントの方法は、足せないし、外せない
    let mut others = Browser::new(&server);
    open_account(&mut others, "bob@example.com", PASSWORD).await;
    let left = others.submit("/account/providers/corp", &[]).await;
    let back = provided.log_in(&left.location.unwrap(), &ANN, nothing());
    let page = others.follow(&back).await;
    assert_eq!(page.status, StatusCode::CONFLICT, "{}", page.text);
    assert!(!page.text.contains("<span>CORP"));
    others.submit(&google, &[]).await;

    // パスワードを外しても、足した方法で同じアカウントに入る
    let removed = browser.submit("/account/password/remove", &[]).await;
    assert_eq!(removed.status, StatusCode::SEE_OTHER);
    let fields = [("email", EMAIL), ("password", PASSWORD)];
    let refused = device.submit("/v1/auth/authorize", &fields).await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    let mut again = Device::new(&server, "laptop");
    let back = come_back(&provided, &mut browser, &again, "corp", &ANN).await;
    again.redeem(&code_from(&back)).await;
    let sessions = again.get("/v1/auth/sessions").await.data();
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 2);
    let page = browser.submit(&google, &[]).await;
    assert_eq!(page.status, StatusCode::CONFLICT);

    // パスワードを付け直す。使われているアドレスは断る
    let set = async |browser: &mut Browser, email: &str, password: &str| {
        let fields = [("email", email), ("password", password)];
        browser.submit("/account/password", &fields).await.status
    };
    assert_eq!(
        set(&mut browser, "bob@example.com", PASSWORD).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        set(&mut browser, EMAIL, "short").await,
        StatusCode::BAD_REQUEST
    );
    let new = "another long password";
    assert_eq!(set(&mut browser, EMAIL, new).await, StatusCode::SEE_OTHER);
    let mut device = Device::new(&server, "phone");
    device.log_in(EMAIL, new).await;

    // 閉じた後は使えない。プロバイダへ行っている間に閉じても、足さない
    browser.submit(&google, &[]).await;
    let left = browser.submit("/account/providers/corp", &[]).await;
    let back = provided.log_in(&left.location.unwrap(), &BOB, nothing());
    let answer = browser.submit("/account/leave", &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let page = browser.follow(&back).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
    let page = open_account(&mut browser, EMAIL, new).await;
    assert!(!page.contains("<span>CORP"), "{page}");
    browser.submit("/account/leave", &[]).await;
    let page = browser.submit(&google, &[]).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
    server.store.close().await.unwrap();
}

/// パスキーを 1 つ持つ認証器
pub struct Authenticator {
    key: EcdsaKeyPair,
    id: Vec<u8>,
    user: String,
    counter: u32,
}

impl Authenticator {
    pub fn new() -> Self {
        let random = SystemRandom::new();
        let algorithm = &ECDSA_P256_SHA256_ASN1_SIGNING;
        let made = EcdsaKeyPair::generate_pkcs8(algorithm, &random).unwrap();
        Self {
            key: EcdsaKeyPair::from_pkcs8(algorithm, made.as_ref(), &random).unwrap(),
            id: uuid::Uuid::new_v4().as_bytes().to_vec(),
            user: String::new(),
            counter: 5,
        }
    }

    fn client_data(kind: &str, options: &Value) -> Vec<u8> {
        let challenge = &options["challenge"];
        json!({ "type": kind, "challenge": challenge, "origin": "https://sync.example" })
            .to_string()
            .into_bytes()
    }

    /// 本人確認をした印の付いたデータ
    fn data(&self, flags: u8) -> Vec<u8> {
        let mut data = Sha256::digest("sync.example").to_vec();
        data.push(0x05 | flags);
        data.extend(self.counter.to_be_bytes());
        data
    }

    pub fn create(&mut self, options: &Value) -> String {
        assert_eq!(options["rp"]["id"], "sync.example");
        let selection = &options["authenticatorSelection"];
        assert_eq!(selection["userVerification"], "required");
        assert_eq!(selection["residentKey"], "required");
        self.user = options["user"]["id"].as_str().unwrap().into();
        let mut data = self.data(0x40);
        data.extend([0; 16]);
        data.extend(u16::try_from(self.id.len()).unwrap().to_be_bytes());
        data.extend(&self.id);
        let info = hex::decode("3059301306072a8648ce3d020106082a8648ce3d030107034200").unwrap();
        let encode = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
        json!({
            "id": encode(&self.id),
            "client_data": encode(&Self::client_data("webauthn.create", options)),
            "authenticator_data": encode(&data),
            "public_key": encode(&[&info, self.key.public_key().as_ref()].concat()),
        })
        .to_string()
    }

    pub fn get(&self, options: &Value) -> String {
        assert_eq!(options["rpId"], "sync.example");
        assert_eq!(options["userVerification"], "required");
        let client_data = Self::client_data("webauthn.get", options);
        let data = self.data(0);
        let signed = [&data[..], &Sha256::digest(&client_data)].concat();
        let sig = self.key.sign(&SystemRandom::new(), &signed).unwrap();
        let encode = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
        json!({
            "id": encode(&self.id),
            "client_data": encode(&client_data),
            "authenticator_data": encode(&data),
            "signature": encode(sig.as_ref()),
            "user_handle": self.user,
        })
        .to_string()
    }
}

pub const LOGIN_OPTIONS: &str = "/v1/auth/passkey/options";
pub const ADD_OPTIONS: &str = "/account/passkeys/options";

/// パスキーを足したアカウントと、その端末
async fn with_passkey(server: &Server, browser: &mut Browser) -> (Device, Authenticator) {
    let mut device = Device::new(server, "desktop");
    device.register(EMAIL).await;
    open_account(browser, EMAIL, PASSWORD).await;
    let mut key = Authenticator::new();
    let options = browser.submit(ADD_OPTIONS, &[]).await.data();
    assert_eq!(options["user"]["name"], EMAIL);
    let credential = key.create(&options);
    let fields = [("name", "My phone"), ("credential", &*credential)];
    let added = browser.submit("/account/passkeys", &fields).await;
    assert_eq!(added.status, StatusCode::SEE_OTHER, "{}", added.text);
    (device, key)
}

pub async fn a_passkey_logs_in(database: &TestDatabase) {
    let server = server(database.store().await, Registration::Open, Vec::new()).await;
    let mut browser = Browser::new(&server);
    let (_, mut key) = with_passkey(&server, &mut browser).await;
    let page = browser.open("/account").await.text;
    let row = removal(&page, "Passkey: My phone");

    // メールアドレスを入れずに、別のブラウザから入る。回数が戻っていても断らない
    for counter in [6, 0] {
        key.counter = counter;
        let mut browser = Browser::new(&server);
        let mut device = Device::new(&server, "laptop");
        let options = browser.submit(LOGIN_OPTIONS, &[]).await.data();
        let credential = key.get(&options);
        let fields = [("credential", &*credential)];
        let answer = browser
            .submit_for(&device, "/v1/auth/passkey", &fields)
            .await;
        device.redeem(&code_from(&answer)).await;
        assert_eq!(device.get("/v1/users/me").await.data()["email"], EMAIL);
    }

    // パスワードを外すと、パスキーが最後の 1 つになる
    let removed = browser.submit("/account/password/remove", &[]).await;
    assert_eq!(removed.status, StatusCode::SEE_OTHER);
    let page = browser.submit(&row, &[]).await;
    assert_eq!(page.status, StatusCode::CONFLICT);
    // 同じパスキーは、2 度登録しない
    let options = browser.submit(ADD_OPTIONS, &[]).await.data();
    // メールアドレスが無くなったので、パスキーの名前で呼ぶ
    assert_eq!(options["user"]["name"], "My phone");
    let known = options["excludeCredentials"].as_array().unwrap();
    assert_eq!(known.len(), 1);
    let credential = key.create(&options);
    let fields = [("name", "Again"), ("credential", &*credential)];
    let page = browser.submit("/account/passkeys", &fields).await;
    assert_eq!(page.status, StatusCode::CONFLICT);
    server.store.close().await.unwrap();
}

pub async fn a_passkey_is_only_good_where_it_was_asked_for(database: &TestDatabase) {
    let server = server(database.store().await, Registration::Open, Vec::new()).await;
    let mut browser = Browser::new(&server);
    let (device, key) = with_passkey(&server, &mut browser).await;
    let account = [("destination", "account")];
    let page = browser.open("/account").await.text;
    let row = removal(&page, "Passkey: My phone");
    let send = async |browser: &mut Browser, credential: &str| {
        let fields = [account[0], ("credential", credential)];
        browser.submit("/v1/auth/passkey", &fields).await.status
    };

    // 1 度だけ使える
    let options = browser.submit(LOGIN_OPTIONS, &[]).await.data();
    let credential = key.get(&options);
    assert_eq!(send(&mut browser, &credential).await, StatusCode::SEE_OTHER);
    let refused = StatusCode::UNAUTHORIZED;
    assert_eq!(send(&mut browser, &credential).await, refused);

    // 別のブラウザに出した値、足すために出した値、出していない値
    let mut other = Browser::new(&server);
    let options = browser.submit(LOGIN_OPTIONS, &[]).await.data();
    assert_eq!(send(&mut other, &key.get(&options)).await, refused);
    let mut options = browser.submit(ADD_OPTIONS, &[]).await.data();
    options["rpId"] = json!("sync.example");
    options["userVerification"] = json!("required");
    assert_eq!(send(&mut browser, &key.get(&options)).await, refused);
    options["challenge"] = json!("A".repeat(43));
    assert_eq!(send(&mut browser, &key.get(&options)).await, refused);

    // 知らない鍵、同じ ID を名乗る別の鍵、壊れたもの
    let options = browser.submit(LOGIN_OPTIONS, &[]).await.data();
    assert_eq!(
        send(&mut browser, &Authenticator::new().get(&options)).await,
        refused
    );
    let options = browser.submit(LOGIN_OPTIONS, &[]).await.data();
    let mut impostor = Authenticator::new();
    impostor.id = key.id.clone();
    assert_eq!(send(&mut browser, &impostor.get(&options)).await, refused);
    assert_eq!(send(&mut browser, "{}").await, refused);

    // ほかのサイトには、値を出さない
    let foreign = browser
        .submit_from("https://evil.example", LOGIN_OPTIONS, &[])
        .await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);
    let closed = Browser::new(&server).submit(ADD_OPTIONS, &[]).await;
    assert_eq!(closed.status, refused);

    // 外したら入れない
    browser.submit(&row, &[]).await;
    let options = browser.submit(LOGIN_OPTIONS, &[]).await.data();
    assert_eq!(send(&mut browser, &key.get(&options)).await, refused);
    assert_eq!(device.get("/v1/users/me").await.status, StatusCode::OK);

    // スクリプトは 1 つだけ
    let script = browser.open("/v1/auth/passkey.js").await;
    assert_eq!(script.status, StatusCode::OK);
    server.store.close().await.unwrap();
}

pub async fn a_server_can_do_without_passwords(database: &TestDatabase) {
    let provided = Provided::start().await;
    let store = database.store().await;
    let before = server(store.clone(), Registration::Open, Vec::new()).await;
    let device = Device::new(&before, "desktop");
    let fields = [("email", EMAIL), ("password", PASSWORD)];
    code_from(&device.submit("/v1/auth/register", &fields).await);

    let login = LoginSettings {
        has_passwords: false,
        providers: vec![provided.oidc()],
        registration: Registration::Open,
    };
    let server = Server::with_login(store.clone(), login).await;
    let device = Device::new(&server, "desktop");
    for path in ["/v1/auth/authorize", "/v1/auth/register"] {
        let refused = device.submit(path, &fields).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{path}");
    }
    let authorization = device.authorization();
    let query: Vec<_> = authorization
        .iter()
        .map(|(name, value)| (*name, &**value))
        .collect();
    let page = server.get_page("/v1/auth/authorize", &query).await;
    assert!(page.text.contains("Continue with CORP"), "{}", page.text);
    assert!(!page.text.contains(r#"type="password""#));
    let page = server.get_page("/v1/auth/register", &query).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    let token = store.create_password_reset(EMAIL).await.unwrap();
    let fields = [("token", &*token)];
    let page = server.get_page("/v1/auth/reset-password", &fields).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    let methods = server.get_page("/v1/auth/methods", &[]).await.data();
    assert_eq!(
        methods,
        json!({ "password": false, "passkey": true, "providers": ["corp"] })
    );

    // 前からの人が、入れなくなる
    let usable = |has_passwords| UsableMethods {
        has_passwords,
        issuers: vec![provided.url.clone()],
        has_passkeys: true,
    };
    assert_eq!(store.locked_out(&usable(false)).await.unwrap(), 1);
    assert_eq!(store.locked_out(&usable(true)).await.unwrap(), 0);
    store.close().await.unwrap();
}

pub async fn operators_see_and_sign_out_accounts(database: &TestDatabase) {
    let server = server(database.store().await, Registration::Open, Vec::new()).await;
    let store = server.store.clone();
    let mut browser = Browser::new(&server);
    let (device, _) = with_passkey(&server, &mut browser).await;
    let mut other = Device::new(&server, "other");
    other.register("bob@example.com").await;

    let accounts = store.accounts().await.unwrap();
    assert_eq!(accounts.len(), 2);
    let ann = accounts
        .iter()
        .find(|account| account.methods.email.as_deref() == Some(EMAIL))
        .unwrap();
    assert_eq!(ann.methods.passkeys[0].name, "My phone");
    for name in [ann.id.to_string(), EMAIL.to_uppercase()] {
        assert_eq!(store.accounts_named(&name).await.unwrap(), [ann.id]);
    }
    assert!(store.accounts_named("x").await.unwrap().is_empty());

    assert_eq!(store.sign_out(ann.id).await.unwrap(), 1);
    let signed_out = device.get("/v1/users/me").await;
    assert_eq!(signed_out.status, StatusCode::UNAUTHORIZED);
    assert_eq!(other.get("/v1/users/me").await.status, StatusCode::OK);
    // 開いていたアカウントのページも
    let page = browser.submit("/account/password/remove", &[]).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
    store.close().await.unwrap();
}
