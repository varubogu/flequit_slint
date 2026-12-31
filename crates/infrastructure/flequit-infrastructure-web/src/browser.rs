//! ブラウザの `fetch` による [`Transport`]
//!
//! 動くのはブラウザの中だけ。feature `wasm` で組み立てる。HTTP の読み方は [`crate::http`]。

use std::time::Duration;

use flequit_model::types::id_types::ProjectId;
use flequit_platform::runtime::timeout;
use flequit_web_api::{ApproveBrowser, AskToJoin, Document, DocumentId, Documents, JoinRequest};
use flequit_web_api::{JoinRequests, Logins, WaitingBrowsers, WebAccess, WriteRequest, Written};
use js_sys::{Object, Reflect, Uint8Array};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use wasm_bindgen::prelude::*;

use crate::AccessToken;
use crate::http::{Lines, failure, unavailable};
use crate::transport::{Transport, TransportError, TransportNotices};

/// 要求 1 つの全体の上限（ミリ秒）。大きな変更を遅い回線で送れる長さにする
const REQUEST_LIMIT: f64 = 5.0 * 60.0 * 1000.0;

/// つないでから、最初のものが届くまで。途中の機器が応答をためていると届かない
const FIRST_SIGN: Duration = Duration::from_secs(15);

/// これだけ何も届かなければ、切れたとみなす。サーバは 25 秒ごとに空のコメントを送る
const SILENCE: Duration = Duration::from_secs(60);

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch)]
    async fn fetch(url: &str, options: &Object) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_name = AbortSignal)]
    type AbortSignal;
    #[wasm_bindgen(static_method_of = AbortSignal, js_class = "AbortSignal", js_name = timeout)]
    fn after(milliseconds: f64) -> JsValue;

    #[wasm_bindgen(extends = Object)]
    type Response;
    #[wasm_bindgen(method, getter)]
    fn status(this: &Response) -> u16;
    #[wasm_bindgen(method, getter)]
    fn body(this: &Response) -> Option<ReadableStream>;
    #[wasm_bindgen(method, catch)]
    async fn text(this: &Response) -> Result<JsValue, JsValue>;

    type ReadableStream;
    #[wasm_bindgen(method, js_name = getReader)]
    fn reader(this: &ReadableStream) -> Reader;

    #[derive(Debug)]
    type Reader;
    #[wasm_bindgen(method, catch)]
    async fn read(this: &Reader) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method)]
    fn cancel(this: &Reader) -> js_sys::Promise;
}

#[wasm_bindgen]
extern "C" {
    /// ログインを受け持つ、ページの側（`web/login.js`）
    #[derive(Debug, Clone)]
    pub type Login;

    /// 新しいアクセストークン。ログインが終わっていれば、`loginRequired` を付けた失敗
    #[wasm_bindgen(method, catch)]
    async fn renew(this: &Login) -> Result<JsValue, JsValue>;

    /// サインアウトして、ページを移る。うまくいけば戻らない
    #[wasm_bindgen(method, catch, js_name = signOut)]
    async fn sign_out(this: &Login) -> Result<JsValue, JsValue>;
}

/// ページの側の失敗
fn login_failure(error: &JsValue) -> TransportError {
    let is_over = Reflect::get(error, &"loginRequired".into()).is_ok_and(|value| value.is_truthy());
    match is_over {
        true => TransportError::LoginRequired,
        false => lost(error),
    }
}

/// 画面を配っているサーバへの要求
#[derive(Debug, Clone)]
pub struct BrowserTransport {
    /// サーバの公開 URL。末尾は `/`
    server: String,
    token: AccessToken,
    login: Login,
}

#[derive(Deserialize)]
struct Success<T> {
    data: T,
}

/// 要求の経路
fn path_of(id: DocumentId) -> String {
    match id {
        DocumentId::Project(ProjectId(id)) => format!("v1/web/projects/{id}"),
        DocumentId::Profile(user) => format!("v1/web/profiles/{user}"),
        DocumentId::Preferences(_) => "v1/web/preferences".into(),
    }
}

/// JavaScript の失敗。`fetch` は、つながらないときにだけ失敗する
fn lost(error: &JsValue) -> TransportError {
    let message = Reflect::get(error, &"message".into())
        .ok()
        .and_then(|message| message.as_string());
    unavailable(message.unwrap_or_else(|| "the request failed".into()))
}

impl BrowserTransport {
    /// `server` は、サーバの公開 URL
    pub fn new(server: &str, token: AccessToken, login: Login) -> Self {
        Self {
            server: format!("{}/", server.trim_end_matches('/')),
            token,
            login,
        }
    }

    /// 期限の切れたアクセストークンは、1 度だけ取り直す
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<String>,
        signal: Option<JsValue>,
    ) -> Result<Response, TransportError> {
        let sent = self.token.header();
        let first = self
            .send_once(method, path, body.clone(), signal.clone())
            .await;
        if !matches!(first, Err(TransportError::LoginRequired)) {
            return first;
        }
        // 待っている間に、別の要求が取り直していることもある
        if self.token.header() == sent {
            let token = self.login.renew().await;
            let token = token.map_err(|error| login_failure(&error))?;
            self.token.set(token.as_string().unwrap_or_default());
        }
        self.send_once(method, path, body, signal).await
    }

    async fn send_once(
        &self,
        method: &str,
        path: &str,
        body: Option<String>,
        signal: Option<JsValue>,
    ) -> Result<Response, TransportError> {
        let set = |object: &Object, key: &str, value: &JsValue| {
            // 普通のオブジェクトへの代入は失敗しない
            let _ = Reflect::set(object, &key.into(), value);
        };
        let headers = Object::new();
        set(&headers, "Authorization", &self.token.header().into());
        let options = Object::new();
        if let Some(body) = body {
            set(&headers, "Content-Type", &"application/json".into());
            set(&options, "body", &body.into());
        }
        set(&options, "method", &method.into());
        set(&options, "headers", &headers);
        // 中身をブラウザのキャッシュに残さない。ほかの場所へは、トークンを付けて送り直さない
        set(&options, "cache", &"no-store".into());
        set(&options, "credentials", &"omit".into());
        set(&options, "redirect", &"error".into());
        if let Some(signal) = signal {
            set(&options, "signal", &signal);
        }
        let url = format!("{}{path}", self.server);
        let response: Response = fetch(&url, &options)
            .await
            .map_err(|error| lost(&error))?
            .unchecked_into();
        if response.status() == 200 {
            return Ok(response);
        }
        let text = text_of(&response).await.unwrap_or_default();
        Err(failure(response.status(), &text))
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<String>,
    ) -> Result<T, TransportError> {
        let limit = AbortSignal::after(REQUEST_LIMIT);
        let response = self.send(method, path, body, Some(limit)).await?;
        let text = text_of(&response).await?;
        let answer: Success<T> = serde_json::from_str(&text)
            .map_err(|error| unavailable(format!("the answer makes no sense: {error}")))?;
        Ok(answer.data)
    }
}

async fn text_of(response: &Response) -> Result<String, TransportError> {
    let text = response.text().await.map_err(|error| lost(&error))?;
    Ok(text.as_string().unwrap_or_default())
}

impl Transport for BrowserTransport {
    type Notices = BrowserNotices;

    async fn documents(&self) -> Result<Documents, TransportError> {
        self.call("GET", "v1/web/documents", None).await
    }

    async fn document(&self, id: DocumentId) -> Result<Document, TransportError> {
        self.call("GET", &path_of(id), None).await
    }

    async fn write(&self, request: &WriteRequest) -> Result<Written, TransportError> {
        let body = serde_json::to_string(request)
            .map_err(|error| TransportError::Refused(error.to_string()))?;
        self.call("POST", "v1/web/writes", Some(body)).await
    }

    async fn join_requests(&self) -> Result<JoinRequests, TransportError> {
        self.call("GET", "v1/web/requests", None).await
    }

    async fn decline(&self, request: &JoinRequest) -> Result<(), TransportError> {
        let JoinRequest {
            project_id,
            user_id,
            root,
            ..
        } = request;
        let path = format!("v1/web/projects/{project_id}/requests/{user_id}/{root}");
        let _: serde_json::Value = self.call("DELETE", &path, None).await?;
        Ok(())
    }

    async fn ask_to_join(&self, request: &AskToJoin) -> Result<(), TransportError> {
        let body = serde_json::to_string(request)
            .map_err(|error| TransportError::Refused(error.to_string()))?;
        let _: serde_json::Value = self.call("POST", "v1/web/joins", Some(body)).await?;
        Ok(())
    }

    async fn withdraw(&self, id: ProjectId) -> Result<(), TransportError> {
        let path = format!("v1/web/joins/{id}");
        let _: serde_json::Value = self.call("DELETE", &path, None).await?;
        Ok(())
    }

    async fn leave(&self, id: ProjectId) -> Result<(), TransportError> {
        let path = format!("v1/web/projects/{id}/leave");
        let _: serde_json::Value = self.call("POST", &path, None).await?;
        Ok(())
    }

    async fn settle(&self) -> Result<(), TransportError> {
        let _: serde_json::Value = self.call("POST", "v1/web/settle", None).await?;
        Ok(())
    }

    async fn web_access(&self) -> Result<WebAccess, TransportError> {
        self.call("GET", "v1/web/access", None).await
    }

    async fn waiting_browsers(&self) -> Result<WaitingBrowsers, TransportError> {
        self.call("GET", "v1/web/browsers", None).await
    }

    async fn approve_browser(
        &self,
        id: Uuid,
        request: &ApproveBrowser,
    ) -> Result<(), TransportError> {
        let body = serde_json::to_string(request)
            .map_err(|error| TransportError::Refused(error.to_string()))?;
        let path = format!("v1/web/browsers/{id}/approve");
        let _: serde_json::Value = self.call("POST", &path, Some(body)).await?;
        Ok(())
    }

    async fn logins(&self) -> Result<Logins, TransportError> {
        self.call("GET", "v1/auth/sessions", None).await
    }

    async fn end_login(&self, id: Uuid) -> Result<(), TransportError> {
        let path = format!("v1/auth/sessions/{id}");
        let _: serde_json::Value = self.call("DELETE", &path, None).await?;
        Ok(())
    }

    async fn sign_out(&self) -> Result<(), TransportError> {
        let left = self.login.sign_out().await;
        left.map(drop).map_err(|error| login_failure(&error))
    }

    async fn notices(&self) -> Result<BrowserNotices, TransportError> {
        let opening = self.send("GET", "v1/sync/events", None, None);
        let response = timeout(FIRST_SIGN, opening)
            .await
            .map_err(|_| unavailable("no change notices come through"))??;
        let body = response
            .body()
            .ok_or_else(|| unavailable("no change notices come through"))?;
        let mut notices = BrowserNotices {
            reader: body.reader(),
            lines: Lines::default(),
            signals: 0,
        };
        match timeout(FIRST_SIGN, notices.more()).await {
            Ok(true) => Ok(notices),
            _ => Err(unavailable("no change notices come through")),
        }
    }
}

/// 開いている通知。捨てると閉じる
#[derive(Debug)]
pub struct BrowserNotices {
    reader: Reader,
    lines: Lines,
    /// 届いて、まだ渡していない合図
    signals: usize,
}

impl BrowserNotices {
    /// 次に届いたものを読む。終わったら `false`
    async fn more(&mut self) -> bool {
        let Ok(part) = self.reader.read().await else {
            return false;
        };
        let Ok(value) = Reflect::get(&part, &"value".into()) else {
            return false;
        };
        let Ok(bytes) = value.dyn_into::<Uint8Array>() else {
            return false;
        };
        self.signals += self.lines.push(&bytes.to_vec());
        true
    }
}

impl TransportNotices for BrowserNotices {
    async fn changed(&mut self) -> bool {
        while self.signals == 0 {
            // 合図でないものが届いたら、待つ時間を数え直す
            if !matches!(timeout(SILENCE, self.more()).await, Ok(true)) {
                return false;
            }
        }
        self.signals = 0;
        true
    }
}

impl Drop for BrowserNotices {
    fn drop(&mut self) {
        let _ = self.reader.cancel();
    }
}
