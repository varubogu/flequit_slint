//! ブラウザとアプリの役をするテスト用の端末。通信はせず、サーバの処理を直接呼ぶ

use std::collections::BTreeMap;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, Response, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::{KeyEntry, ReceiveKey, SecretKey};
use flequit_server::config::{LoginSettings, Registration};
use flequit_server::http;
use flequit_server::page_files::PageFiles;
use flequit_server::store::Store;
use flequit_sync::{ContentMode, LinkProof, Principal};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::timeout;
use tower::ServiceExt;
use url::Url;
use url::form_urlencoded::Serializer;
use uuid::Uuid;

pub const SERVER: &str = "https://sync.example/";
pub const PASSWORD: &str = "a long password";
pub const REDIRECT: &str = "http://127.0.0.1:49152/callback";

/// ブラウザに配る画面の代わり
pub fn page() -> PageFiles {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("index.html"), "<p>the page</p>").unwrap();
    std::fs::write(folder.path().join("start.js"), "start()").unwrap();
    PageFiles::load(folder.path()).unwrap()
}

/// 応答の状態と本体
pub struct Answer {
    pub status: StatusCode,
    pub location: Option<Url>,
    /// 付けられたクッキー（`名前=値`）
    pub cookies: Vec<String>,
    pub headers: HeaderMap,
    pub text: String,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|_| panic!("not JSON: {}", self.text))
    }

    pub fn data(&self) -> Value {
        assert_eq!(self.status, StatusCode::OK, "{}", self.text);
        self.json()["data"].clone()
    }

    pub fn error(&self) -> (u16, String) {
        let code = self.json()["error"]["code"].as_str().unwrap().to_string();
        (self.status.as_u16(), code)
    }
}

#[derive(Clone)]
pub struct Server {
    pub store: Store,
    router: Router,
}

impl Server {
    pub async fn new(store: Store, registration: Registration) -> Self {
        Self::with_content(store, registration, ContentMode::Readable).await
    }

    pub async fn with_content(
        store: Store,
        registration: Registration,
        content: ContentMode,
    ) -> Self {
        store.set_content_target(content).await.unwrap();
        Self::with_login(store, LoginSettings::passwords(registration)).await
    }

    pub async fn with_login(store: Store, login: LoginSettings) -> Self {
        Self::with_web(store, login, Some(page())).await
    }

    pub async fn with_web(store: Store, login: LoginSettings, page: Option<PageFiles>) -> Self {
        let router = http::router(store.clone(), Url::parse(SERVER).unwrap(), login, page)
            .await
            .unwrap();
        Self { store, router }
    }

    pub async fn send(&self, request: Request<Body>) -> Answer {
        let is_page = request.uri().path().starts_with("/app");
        let response: Response<Body> = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        if !is_page {
            assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        }
        let location = response.headers().get(header::LOCATION).map(|url| {
            let here = Url::parse(SERVER).unwrap();
            here.join(url.to_str().unwrap()).unwrap()
        });
        let cookies = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|cookie| {
                let cookie = cookie.to_str().unwrap();
                for part in ["__Host-", "; Path=/;", "; HttpOnly", "; Secure"] {
                    assert!(cookie.contains(part), "{cookie}");
                }
                // 画面を続けて使う値は、ほかのサイトからの移動でも送られない
                let is_strict = cookie.starts_with("__Host-flequit-session")
                    || cookie.starts_with("__Host-flequit-verifier");
                let same_site = match is_strict {
                    true => "; SameSite=Strict",
                    false => "; SameSite=Lax",
                };
                assert!(cookie.contains(same_site), "{cookie}");
                cookie.split(';').next().unwrap().to_string()
            })
            .collect();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        Answer {
            status,
            location,
            cookies,
            headers,
            text: String::from_utf8(body.to_vec()).unwrap(),
        }
    }

    pub async fn get_page(&self, path: &str, fields: &[(&str, &str)]) -> Answer {
        let query = Serializer::new(String::new()).extend_pairs(fields).finish();
        self.send(
            Request::get(format!("{path}?{query}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    pub async fn submit(&self, path: &str, origin: &str, fields: &[(&str, &str)]) -> Answer {
        let form = Serializer::new(String::new()).extend_pairs(fields).finish();
        self.send(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::ORIGIN, origin)
                .body(Body::from(form))
                .unwrap(),
        )
        .await
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Answer {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        self.send(request.body(body).unwrap()).await
    }
}

/// クッキーを持つブラウザ
pub struct Browser {
    server: Server,
    cookies: BTreeMap<String, String>,
}

impl Browser {
    pub fn new(server: &Server) -> Self {
        Self {
            server: server.clone(),
            cookies: BTreeMap::new(),
        }
    }

    async fn send(&mut self, request: axum::http::request::Builder, body: Body) -> Answer {
        let cookies: Vec<String> = self
            .cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let request = request.header(header::COOKIE, cookies.join("; "));
        let answer = self.server.send(request.body(body).unwrap()).await;
        for cookie in &answer.cookies {
            let (name, value) = cookie.split_once('=').unwrap();
            self.cookies.insert(name.into(), value.into());
        }
        answer
    }

    /// ページのスクリプトからの要求
    pub async fn call(&mut self, path: &str, body: Value) -> Answer {
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, "https://sync.example");
        self.send(request, Body::from(body.to_string())).await
    }

    pub fn forget_cookies(&mut self) {
        self.cookies.clear();
    }

    pub async fn open(&mut self, path: &str) -> Answer {
        self.send(Request::get(path), Body::empty()).await
    }

    /// `url` へ移る。このサーバの URL だけ
    pub async fn follow(&mut self, url: &Url) -> Answer {
        assert!(url.as_str().starts_with(SERVER), "{url}");
        self.open(&url[url::Position::BeforePath..]).await
    }

    pub async fn submit(&mut self, path: &str, fields: &[(&str, &str)]) -> Answer {
        self.submit_from("https://sync.example", path, fields).await
    }

    pub async fn submit_from(
        &mut self,
        origin: &str,
        path: &str,
        fields: &[(&str, &str)],
    ) -> Answer {
        let form = Serializer::new(String::new()).extend_pairs(fields).finish();
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ORIGIN, origin);
        self.send(request, Body::from(form)).await
    }

    /// `device` のためのログインとして送る
    pub async fn submit_for(
        &mut self,
        device: &Device,
        path: &str,
        input: &[(&str, &str)],
    ) -> Answer {
        let authorization = device.authorization();
        let mut fields: Vec<(&str, &str)> = input.to_vec();
        fields.extend(authorization.iter().map(|(name, value)| (*name, &**value)));
        self.submit(path, &fields).await
    }
}

/// 1 台の端末
pub struct Device {
    pub server: Server,
    pub id: Uuid,
    pub name: String,
    pub access: String,
    pub refresh: String,
    verifier: String,
}

impl Device {
    pub fn new(server: &Server, name: &str) -> Self {
        Self {
            server: server.clone(),
            id: Uuid::new_v4(),
            name: name.into(),
            access: String::new(),
            refresh: String::new(),
            verifier: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        }
    }

    /// ログイン画面の URL に付ける値
    pub fn authorization(&self) -> Vec<(&'static str, String)> {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&self.verifier));
        vec![
            ("redirect_uri", REDIRECT.into()),
            ("state", "the state".into()),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256".into()),
            ("device_id", self.id.to_string()),
            ("device_name", self.name.clone()),
        ]
    }

    /// 画面に入力して送る
    pub async fn submit(&self, path: &str, input: &[(&str, &str)]) -> Answer {
        let authorization = self.authorization();
        let mut fields: Vec<(&str, &str)> = input.to_vec();
        fields.extend(authorization.iter().map(|(name, value)| (*name, &**value)));
        self.server
            .submit(path, "https://sync.example", &fields)
            .await
    }

    /// 端末鍵 `key` の承認を頼む
    pub async fn ask_for_approval(&self, person: Principal, key: &SecretKey) -> Answer {
        let entry = KeyEntry::receive(person.user, ReceiveKey([7; 32]), key);
        self.post(
            "/v1/device-requests",
            json!({ "receive_key": to_values(&[entry])[0] }),
        )
        .await
    }

    pub async fn log_in(&mut self, email: &str, password: &str) {
        let answer = self
            .submit(
                "/v1/auth/authorize",
                &[("email", email), ("password", password)],
            )
            .await;
        let code = code_from(&answer);
        self.redeem(&code).await;
    }

    pub async fn register(&mut self, email: &str) {
        let answer = self
            .submit(
                "/v1/auth/register",
                &[("email", email), ("password", PASSWORD)],
            )
            .await;
        let code = code_from(&answer);
        self.redeem(&code).await;
    }

    pub async fn redeem(&mut self, code: &str) {
        let answer = self.try_redeem(code).await;
        self.keep(&answer.data());
    }

    pub async fn try_redeem(&self, code: &str) -> Answer {
        self.token(json!({
            "grant_type": "authorization_code",
            "code": code,
            "code_verifier": self.verifier,
        }))
        .await
    }

    pub async fn refresh_with(&self, token: &str) -> Answer {
        self.token(json!({ "grant_type": "refresh_token", "refresh_token": token }))
            .await
    }

    async fn token(&self, body: Value) -> Answer {
        self.server
            .call(Method::POST, "/v1/auth/token", None, Some(body))
            .await
    }

    pub fn keep(&mut self, tokens: &Value) {
        self.access = tokens["access_token"].as_str().unwrap().into();
        self.refresh = tokens["refresh_token"].as_str().unwrap().into();
    }

    pub async fn get(&self, path: &str) -> Answer {
        self.server
            .call(Method::GET, path, Some(&self.access), None)
            .await
    }

    pub async fn post(&self, path: &str, body: Value) -> Answer {
        self.server
            .call(Method::POST, path, Some(&self.access), Some(body))
            .await
    }

    pub async fn delete(&self, path: &str) -> Answer {
        self.server
            .call(Method::DELETE, path, Some(&self.access), None)
            .await
    }

    pub async fn nonce(&self) -> [u8; 32] {
        let data = self.post("/v1/users/challenge", json!({})).await.data();
        hex::decode(data["nonce"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap()
    }

    /// ②を結び付ける
    pub async fn link(
        &self,
        key: &SecretKey,
        principal: Principal,
        entries: &[KeyEntry],
    ) -> Answer {
        let nonce = self.nonce().await;
        let proof = LinkProof::sign(key, SERVER, &nonce, principal);
        self.send_proof(&nonce, &proof, entries).await
    }

    pub async fn send_proof(
        &self,
        nonce: &[u8; 32],
        proof: &LinkProof,
        entries: &[KeyEntry],
    ) -> Answer {
        self.post(
            "/v1/users/link",
            json!({
                "user_id": proof.principal.user.to_string(),
                "root": proof.principal.root.to_hex(),
                "public_key": hex::encode(proof.public_key.as_bytes()),
                "nonce": hex::encode(nonce),
                "sig": URL_SAFE_NO_PAD.encode(proof.sig),
                "keys": to_values(entries),
            }),
        )
        .await
    }

    pub async fn add_keys(&self, entries: &[KeyEntry]) -> Answer {
        self.post("/v1/users/me/keys", json!({ "keys": to_values(entries) }))
            .await
    }

    pub async fn is_approved(&self) -> bool {
        self.get("/v1/users/me").await.data()["is_approved"]
            .as_bool()
            .unwrap()
    }
}

pub fn to_values(entries: &[KeyEntry]) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| serde_json::from_str(&entry.to_json()).unwrap())
        .collect()
}

/// アプリへ戻す応答から認可コードを取り出す
pub fn code_from(answer: &Answer) -> String {
    let url = answer
        .location
        .as_ref()
        .unwrap_or_else(|| panic!("{} {}", answer.status, answer.text));
    assert!(url.as_str().starts_with(REDIRECT), "{url}");
    let value = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    assert_eq!(value("state").as_deref(), Some("the state"));
    value("code").unwrap()
}

/// 開いている更新の通知
pub struct Listening(Body);

/// 届くはずのものを待つ上限
const PATIENCE: Duration = Duration::from_secs(5);

impl Device {
    pub async fn try_listen(&self) -> Response<Body> {
        let request = Request::get("/v1/sync/events")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.access))
            .body(Body::empty())
            .unwrap();
        self.server.router.clone().oneshot(request).await.unwrap()
    }

    /// 更新の通知を開き、通ったことが分かるまで待つ
    pub async fn listen(&self) -> Listening {
        let response = self.try_listen().await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "text/event-stream");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(headers["x-accel-buffering"], "no");
        let mut listening = Listening(response.into_body());
        assert_eq!(listening.next().await.as_deref(), Some(": ready\n\n"));
        listening
    }
}

impl Listening {
    async fn next(&mut self) -> Option<String> {
        let frame = timeout(PATIENCE, self.0.frame())
            .await
            .expect("nothing came")?;
        let data = frame.unwrap().into_data().unwrap();
        Some(String::from_utf8(data.to_vec()).unwrap())
    }

    /// 合図が届く
    pub async fn hears(&mut self) {
        let event = self.next().await;
        assert_eq!(event.as_deref(), Some("event: changed\ndata: {}\n\n"));
    }

    /// しばらく待っても、何も届かず、閉じもしない
    pub async fn hears_nothing(&mut self) {
        let frame = timeout(Duration::from_millis(300), self.0.frame()).await;
        assert!(frame.is_err(), "{frame:?}");
    }

    /// サーバが閉じる
    pub async fn ends(mut self) {
        assert_eq!(self.next().await, None);
    }
}
