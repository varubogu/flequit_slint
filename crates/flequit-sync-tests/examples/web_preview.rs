//! ブラウザの画面を、本物のサーバにつないで動かす（開発用）
//!
//! ```sh
//! cargo run -p flequit-sync-tests --example web_preview
//! ```
//!
//! 使い捨てのサーバに 1 人を登録し、最初のプロジェクトを載せて、`web/` のファイルと一緒に配る。ブラウザのログインは
//! まだ無いので、承認済みの端末のアクセストークンを `session.json` で渡す。**だれでも読めるので、手元だけで使う。**

#[path = "../tests/two_devices/support.rs"]
#[allow(dead_code)]
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Path as UrlPath, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyId, KeyRole, SecretKey};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_server::config::{LoginSettings, Registration};
use flequit_server::http;
use flequit_sync::Principal;
use serde_json::{Value, json};
use support::{ContentMode, Device, EMAIL, Server, paired};
use tokio::sync::Mutex;
use url::Url;

const ADDRESS: &str = "127.0.0.1:8080";

struct Preview {
    url: Url,
    /// 止まらないように持っておく
    _server: Server,
    me: Principal,
    /// このブラウザの代わりにログインしている端末のもの。使うたびに替わる
    refresh_token: Mutex<String>,
}

fn secret(device: &Device, kind: &str) -> Vec<u8> {
    let names = device.store.names();
    let name = names.iter().find(|name| name.contains(kind)).unwrap();
    device.store.read_secret(name).unwrap().unwrap()
}

/// サーバに、`device` の②の代わりに署名することを認める
async fn delegate(server: &Server, device: &Device) -> Principal {
    let id = device.user().await;
    let users = &device.repositories.users;
    let mut user = users.find_by_id(&id).await.unwrap().unwrap();
    let me = Principal {
        user: id,
        root: KeyId::from_hex(user.signing_root.as_deref().unwrap()).unwrap(),
    };
    let key = server.store.web_key(&me).await.unwrap();
    let by = SecretKey::from_bytes(&secret(device, "signing-device-").try_into().unwrap());
    let entry = KeyEntry::add(id, KeyRole::Server, key.public_key, &by);
    user.signing_keys.push(entry.to_json());
    user.updated_by = id;
    users.save(&user, &id, &Utc::now()).await.unwrap();
    server.store.add_key_entries(&me, &[entry]).await.unwrap();
    device.sync().await;
    me
}

async fn session(State(preview): State<Arc<Preview>>) -> Json<Value> {
    let mut refresh_token = preview.refresh_token.lock().await;
    // トークンは、発行した入口でしか使えない
    let url = format!("http://{ADDRESS}/v1/auth/token");
    let request = json!({ "grant_type": "refresh_token", "refresh_token": *refresh_token });
    let answer = tokio::task::spawn_blocking(move || {
        let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
        let mut answer = agent
            .post(&url)
            .header("Content-Type", "application/json")
            .send(request.to_string())
            .unwrap();
        answer.body_mut().read_to_string().unwrap()
    });
    let answer: Value = serde_json::from_str(&answer.await.unwrap()).unwrap();
    let tokens = &answer["data"];
    *refresh_token = tokens["refresh_token"].as_str().unwrap().into();
    Json(json!({
        "server": preview.url.as_str(),
        "token": tokens["access_token"],
        "user": preview.me.user.to_string(),
        "root": preview.me.root.to_hex(),
        "email": EMAIL,
    }))
}

async fn file(UrlPath(path): UrlPath<String>) -> Response {
    let path = if path.is_empty() {
        "index.html".into()
    } else {
        path
    };
    let content_type = match Path::new(&path).extension().and_then(|kind| kind.to_str()) {
        Some("html") => "text/html",
        Some("js") => "text/javascript",
        Some("wasm") => "application/wasm",
        Some("ttf") => "font/ttf",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if path.split('/').any(|part| part == "..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web");
    match std::fs::read(root.join(path)) {
        Ok(content) => ([(header::CONTENT_TYPE, content_type)], content).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::main]
async fn main() {
    let listener = tokio::net::TcpListener::bind(ADDRESS)
        .await
        .expect("port 8080 is free");
    let server = Server::start(ContentMode::Readable).await;
    let (app, browser, _) = paired(&server).await;
    let me = delegate(&server, &app).await;

    let url = Url::parse("http://localhost:8080/").unwrap();
    let login = LoginSettings::passwords(Registration::Closed);
    let api = http::router(server.store.clone(), url.clone(), login, true)
        .await
        .unwrap();
    let preview = Arc::new(Preview {
        refresh_token: Mutex::new(String::from_utf8(secret(&browser, "server-token-")).unwrap()),
        url,
        _server: server,
        me,
    });
    let page = Router::new()
        .route("/app/session.json", get(session))
        .route("/app", get(|| async { Redirect::permanent("/app/") }))
        .route("/app/", get(|| file(UrlPath(String::new()))))
        .route("/app/{*path}", get(file))
        .with_state(preview.clone());
    println!("Flequit runs at {}app/", preview.url);
    axum::serve(listener, api.merge(page)).await.unwrap();
}
