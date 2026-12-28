//! ブラウザのログインを、アプリが承認し、やめさせるまでのテスト

use std::collections::HashMap;

use flequit_core::facades::account_facades;
use flequit_core::facades::web_access_facades::{self as web_access, WebAccess};
use flequit_web_api::ProjectEdit;
use serde_json::{Value, json};
use url::Url;

use super::calendars::{save, task};
use super::support::{EMAIL, PASSWORD, paired};
use super::web::{Browser, task_on};
use super::*;

/// ログイン画面を通ってきたブラウザ
pub struct LoggedIn {
    server: Url,
    agent: ureq::Agent,
    pub session: Value,
}

/// クッキーを持って要求し、応答のクッキーを覚える
struct Visit<'a> {
    agent: &'a ureq::Agent,
    cookies: HashMap<String, String>,
}

impl Visit<'_> {
    fn keep(&mut self, headers: &ureq::http::HeaderMap) {
        for cookie in headers.get_all("set-cookie") {
            let pair = cookie.to_str().unwrap().split(';').next().unwrap();
            let (name, value) = pair.split_once('=').unwrap();
            self.cookies.insert(name.into(), value.into());
        }
    }

    fn cookie(&self) -> String {
        let pairs = self.cookies.iter();
        let pairs: Vec<String> = pairs
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        pairs.join("; ")
    }
}

impl LoggedIn {
    pub async fn new(server: &Server) -> Self {
        Self::through(server, "authorize").await
    }

    /// `page` は `authorize` か `register`
    pub async fn through(server: &Server, page: &'static str) -> Self {
        let server = Url::parse(&server.url).unwrap();
        tokio::task::spawn_blocking(move || Self::log_in(server, page))
            .await
            .unwrap()
    }

    fn log_in(server: Url, page: &str) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .into();
        let mut visit = Visit {
            agent: &agent,
            cookies: HashMap::new(),
        };
        let origin = server.origin().ascii_serialization();
        let place = |headers: &ureq::http::HeaderMap| {
            server.join(headers["location"].to_str().unwrap()).unwrap()
        };

        let start = server.join("v1/web/login").unwrap();
        let answer = visit.agent.get(start.as_str()).call().unwrap();
        visit.keep(answer.headers());
        let mut form = place(answer.headers());
        let mut fields: Vec<(String, String)> = form.query_pairs().into_owned().collect();
        fields.push(("email".into(), EMAIL.into()));
        fields.push(("password".into(), PASSWORD.into()));
        form.set_query(None);
        form.set_path(
            &form
                .path()
                .replace("/auth/authorize", &format!("/auth/{page}")),
        );
        let answer = visit
            .agent
            .post(form.as_str())
            .header("Origin", &origin)
            .header("Cookie", visit.cookie())
            .send_form(fields)
            .unwrap();
        visit.keep(answer.headers());
        let back = place(answer.headers());
        assert_eq!(back.path(), "/app/");
        let code = back.query_pairs().find(|(name, _)| name == "code");
        let code = json!({ "code": code.unwrap().1 });

        let exchange = server.join("v1/web/session").unwrap();
        let mut answer = visit
            .agent
            .post(exchange.as_str())
            .header("Origin", &origin)
            .header("Cookie", visit.cookie())
            .header("Content-Type", "application/json")
            .send(code.to_string())
            .unwrap();
        let answer = answer.body_mut().read_to_string().unwrap();
        let mut answer: Value = serde_json::from_str(&answer).unwrap();
        Self {
            server,
            session: answer["data"].take(),
            agent,
        }
    }

    fn code(&self) -> &str {
        self.session["confirmation_code"].as_str().unwrap()
    }

    pub async fn post(&self, path: &str, body: Value) -> Value {
        let url = self.server.join(path).unwrap();
        let token = self.session["access_token"].as_str().unwrap();
        let request = self
            .agent
            .post(url.as_str())
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json");
        let sent = tokio::task::spawn_blocking(move || {
            let mut answer = request.send(body.to_string()).unwrap();
            (answer.status(), answer.body_mut().read_to_string().unwrap())
        });
        let (status, text) = sent.await.unwrap();
        assert_eq!(status, 200, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()["data"].take()
    }

    /// 文書の一覧を求めたときの状態
    pub async fn reads(&self) -> u16 {
        let url = self.server.join("v1/web/documents").unwrap();
        let token = self.session["access_token"].as_str().unwrap();
        let request = self
            .agent
            .get(url.as_str())
            .header("Authorization", format!("Bearer {token}"));
        let sent = tokio::task::spawn_blocking(move || request.call().unwrap());
        sent.await.unwrap().status().as_u16()
    }
}

pub async fn access(device: &Device) -> WebAccess {
    web_access::access(&device.repositories, &device.store)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_lets_a_browser_in_and_out() {
    let server = Server::start(ContentMode::Readable).await;
    let (a, b, project) = paired(&server).await;
    let (repositories, store) = (&a.repositories, &a.store);
    assert_eq!(access(&a).await, WebAccess::Off);
    let page = LoggedIn::new(&server).await;
    assert_eq!(page.reads().await, 403);

    let waiting = web_access::waiting_browsers(repositories, store).await;
    let waiting = waiting.unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].confirmation_code, page.code());
    // 見比べた値が違えば、鍵も認めない
    let id = &waiting[0].id;
    let wrong = web_access::approve_browser(repositories, store, id, "000000 000000").await;
    assert!(wrong.is_err());
    assert_eq!(access(&a).await, WebAccess::Off);
    web_access::approve_browser(repositories, store, id, page.code())
        .await
        .unwrap();
    assert_eq!(page.reads().await, 200);
    assert_eq!(access(&b).await, WebAccess::On);

    // 認めたことは、プロフィールにも載る
    b.sync().await;
    for device in [&a, &b] {
        let keys = account_facades::device_keys(&device.repositories).await;
        let keys = keys.unwrap();
        assert!(keys.iter().any(|key| key.role == "server" && !key.revoked));
    }

    // まだ受け取っていない変更も、やめた後に残る
    let mut packing = task(&a, &project, "Pack").await;
    save(&a, &packing).await;
    a.sync().await;
    let browser = Browser::of(&server, &a).await;
    let (seen, _) = browser.project(project).await;
    packing.title = "Pack the tent".into();
    let edit = ProjectEdit::PutTask(Box::new(packing.clone()));
    browser.edit(project, &seen, vec![edit]).await.unwrap();
    web_access::turn_off(repositories, store).await.unwrap();
    assert_eq!(page.reads().await, 401);
    assert_eq!(access(&a).await, WebAccess::Off);
    b.sync().await;
    for device in [&a, &b] {
        assert_eq!(
            task_on(device, &project, &packing).await.title,
            "Pack the tent"
        );
    }
    let keys = account_facades::device_keys(&b.repositories).await.unwrap();
    assert!(keys.iter().any(|key| key.role == "server" && key.revoked));

    // 始め直せる
    web_access::turn_on(repositories, store).await.unwrap();
    assert_eq!(access(&b).await, WebAccess::On);
    let page = LoggedIn::new(&server).await;
    assert_eq!(page.reads().await, 403, "a new browser waits as before");
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_and_browsers_are_signed_out_from_elsewhere() {
    let server = Server::start(ContentMode::Readable).await;
    let (a, b, _) = paired(&server).await;
    let page = LoggedIn::new(&server).await;
    let sessions = web_access::sessions(&a.repositories, &a.store).await;
    let sessions = sessions.unwrap();
    assert_eq!(sessions.len(), 3);
    assert_eq!(sessions.iter().filter(|one| one.is_browser).count(), 1);
    for session in sessions.iter().filter(|one| !one.is_current) {
        web_access::end(&a.repositories, &a.store, &session.id)
            .await
            .unwrap();
    }
    assert_eq!(page.reads().await, 401);
    let refused = b.try_sync().await;
    assert!(matches!(refused, Err(ServerSyncError::LoginRequired)));
    a.sync().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_cannot_read_has_no_web_page() {
    let server = Server::start(ContentMode::Sealed).await;
    let (a, _, _) = paired(&server).await;
    assert_eq!(access(&a).await, WebAccess::Unavailable);
    let waiting = web_access::waiting_browsers(&a.repositories, &a.store).await;
    assert!(waiting.unwrap().is_empty());
    let sessions = web_access::sessions(&a.repositories, &a.store).await;
    assert_eq!(sessions.unwrap().len(), 2);
}
