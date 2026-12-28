//! ブラウザの画面を配ることと、そのためのログイン
//!
//! ログインを続ける値はクッキーにだけ置く。スクリプトには、15 分で切れるアクセストークンだけを渡す。
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「ログインと承認」「配り方と守り」

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::KeyEntry;
use flequit_sync::api::{Done, Success};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::account::is_ours;
use super::auth::Watcher;
use super::browser::{self, SameSite};
use super::error::ApiError;
use super::pages::Authorization;
use super::text::Text;
use super::users::fixed_hex;
use super::{App, Body, Reply, Shared, reply, token};
use crate::page_files::INDEX;
use crate::secret::{random_token, token_hash};
use crate::store::{Client, IssuedTokens, REFRESH_TOKEN_LIFETIME, Session, StoreError, WebStart};

/// 画面の場所。公開 URL からの相対
pub const PATH: &str = "app/";

/// ログイン画面を開いてから、戻ってくるまで
const LOGIN_LIFETIME: u32 = 60 * 60;

/// 自分のサーバのファイルと通信だけを許す
const POLICY: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; \
    style-src 'self'; connect-src 'self'; img-src 'self'; font-src 'self'; \
    manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub fn routes() -> Router<App> {
    Router::new()
        .route("/app", get(async || Redirect::permanent("/app/")))
        .route("/app/", get(index))
        .route("/app/{*path}", get(file))
        .route("/v1/web/login", get(login))
        .route("/v1/web/session", get(view).post(begin))
        .route("/v1/web/session/renew", post(renew))
        .route("/v1/web/session/end", post(end))
        .route("/v1/web/recovery/challenge", post(recovery_challenge))
        .route("/v1/web/recovery", post(recover))
        .route("/v1/web/start/challenge", post(start_challenge))
        .route("/v1/web/start", post(start))
}

async fn index(State(App(app)): State<App>, headers: HeaderMap) -> Response {
    send_file(&app, &headers, INDEX)
}

async fn file(
    State(App(app)): State<App>,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    send_file(&app, &headers, &path)
}

fn send_file(app: &Shared, headers: &HeaderMap, path: &str) -> Response {
    let Some(file) = app.page.as_ref().and_then(|page| page.files.get(path)) else {
        return ApiError::from(StoreError::NotFound).into_response();
    };
    let lists = |name: HeaderName, wanted: &str| {
        headers
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|value| value.split(';').next().is_some_and(|v| v.trim() == wanted))
    };
    // 写しは持たせるが、使う前に毎回確かめさせる。新しくしたサーバと、古い画面が混ざらない
    let common = [
        (header::CACHE_CONTROL, "no-cache"),
        (header::ETAG, &*file.tag),
        (header::VARY, "Accept-Encoding"),
        (header::CONTENT_SECURITY_POLICY, POLICY),
    ];
    if lists(header::IF_NONE_MATCH, &file.tag) {
        return (StatusCode::NOT_MODIFIED, common).into_response();
    }
    let kind = [(header::CONTENT_TYPE, file.content_type)];
    match lists(header::ACCEPT_ENCODING, "gzip") {
        true => {
            let encoding = [(header::CONTENT_ENCODING, "gzip")];
            (common, kind, encoding, file.compressed.clone()).into_response()
        }
        false => (common, kind, file.body.clone()).into_response(),
    }
}

/// 承認の画面に出す名前（「Firefox (Windows)」）。名乗っているだけなので、見分ける助けにしかならない
fn name_of(headers: &HeaderMap) -> String {
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    // ほかのブラウザの名前も名乗るものがあるので、名乗られる側を後に見る
    let find = |names: &[(&str, &'static str)]| {
        names
            .iter()
            .find(|(mark, _)| agent.contains(mark))
            .map(|(_, name)| *name)
    };
    let browser = find(&[
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("SamsungBrowser", "Samsung Internet"),
        ("Firefox/", "Firefox"),
        ("FxiOS", "Firefox"),
        ("CriOS", "Chrome"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ]);
    let system = find(&[
        ("Android", "Android"),
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Windows", "Windows"),
        ("Mac OS X", "macOS"),
        ("CrOS", "ChromeOS"),
        ("Linux", "Linux"),
    ]);
    let browser = browser.unwrap_or(Text::of(headers).browser);
    match system {
        Some(system) => format!("{browser} ({system})"),
        None => browser.into(),
    }
}

/// ログイン画面へ送る。認可コードを換える値はクッキーに置くので、スクリプトも、ほかのブラウザも換えられない
async fn login(State(App(app)): State<App>, headers: HeaderMap) -> Result<Response, ApiError> {
    let page = app.page_url().ok_or(StoreError::NotFound)?;
    app.store.readable_only().await?;
    // 2 つのタブで始めても、先のものが使えなくならない
    let verifier = browser::read(&app, &headers, browser::VERIFIER)
        .filter(|value| value.len() == 43)
        .map_or_else(random_token, Into::into);
    let challenge = URL_SAFE_NO_PAD.encode(token_hash(&verifier));
    let authorization = Authorization::for_browser(page, challenge, &name_of(&headers));
    let address = authorization.address("/v1/auth/authorize");
    let mut response = Redirect::to(&address).into_response();
    browser::write_for(
        &app,
        &mut response,
        browser::VERIFIER,
        &verifier,
        LOGIN_LIFETIME,
        SameSite::Strict,
    )?;
    Ok(response)
}

/// ログインの様子。承認されるまで、これより先は何も見せない
#[derive(Serialize)]
struct LoginState {
    session_id: String,
    /// ②がまだ無ければ無い
    user_id: Option<String>,
    /// ②が無くても、アプリを使わずにここで始められる
    can_start: bool,
    root: Option<String>,
    /// アカウントの名前
    email: String,
    is_approved: bool,
    /// 代わりに署名することを、サーバに認めてある
    is_delegated: bool,
    /// 承認を待つ間、画面に出す値
    confirmation_code: Option<String>,
}

#[derive(Serialize)]
struct Tokens {
    access_token: String,
    expires_in: u64,
    /// 配っている画面の版。開いている画面と違えば、開き直してもらう
    version: String,
    #[serde(flatten)]
    state: LoginState,
}

async fn describe(app: &Shared, session: &Session) -> Result<LoginState, StoreError> {
    let is_delegated = match &session.principal {
        Some(principal) => app
            .store
            .existing_web_key(principal)
            .await?
            .is_some_and(|key| key.is_approved),
        None => false,
    };
    Ok(LoginState {
        session_id: session.id.to_string(),
        user_id: session.principal.map(|person| person.user.as_str()),
        can_start: app.store.may_start_on_web(session).await?,
        root: session.principal.map(|person| person.root.to_hex()),
        email: app.store.name_of(session.account).await?,
        is_approved: session.is_approved,
        is_delegated,
        confirmation_code: match session.is_approved {
            true => None,
            false => app.store.confirmation_code(session.id).await?,
        },
    })
}

/// クッキーを使う経路。ほかのサイトからの要求を断る
fn from_the_page(app: &Shared, headers: &HeaderMap) -> Result<(), ApiError> {
    match is_ours(app, headers) {
        true => Ok(()),
        false => Err(StoreError::NotAllowed("another site").into()),
    }
}

async fn answer(app: &Shared, session: &Session, refresh: &str) -> Result<Response, ApiError> {
    let tokens = Tokens {
        access_token: app.tokens.issue(session),
        expires_in: token::LIFETIME,
        version: app
            .page
            .as_ref()
            .map_or_else(String::new, |page| page.files.version().into()),
        state: describe(app, session).await?,
    };
    let mut response = axum::Json(Success::new(tokens)).into_response();
    write_session(
        app,
        &mut response,
        refresh,
        REFRESH_TOKEN_LIFETIME.as_secs(),
    )?;
    Ok(response)
}

fn write_session(
    app: &Shared,
    response: &mut Response,
    value: &str,
    lifetime: u64,
) -> Result<(), StoreError> {
    let lifetime = u32::try_from(lifetime).unwrap_or(u32::MAX);
    let name = browser::SESSION;
    browser::write_for(app, response, name, value, lifetime, SameSite::Strict)
}

#[derive(Deserialize)]
struct Begin {
    code: String,
}

/// 認可コードをログインに換える。このブラウザの前のログインは終わる
async fn begin(
    State(App(app)): State<App>,
    headers: HeaderMap,
    Body(request): Body<Begin>,
) -> Result<Response, ApiError> {
    from_the_page(&app, &headers)?;
    app.store.readable_only().await?;
    let verifier =
        browser::read(&app, &headers, browser::VERIFIER).ok_or_else(ApiError::unauthorized)?;
    let IssuedTokens {
        session,
        refresh_token,
    } = app
        .store
        .redeem_authorization_code(&request.code, verifier, Client::Browser)
        .await?;
    if let Some(earlier) = browser::read(&app, &headers, browser::SESSION) {
        app.store.revoke(earlier).await?;
    }
    if session.is_approved {
        carry_keys(&app, &session).await;
    }
    answer(&app, &session, &refresh_token).await
}

/// 続いているログインの、新しいアクセストークン
async fn renew(State(App(app)): State<App>, headers: HeaderMap) -> Result<Response, ApiError> {
    from_the_page(&app, &headers)?;
    app.store.readable_only().await?;
    let token =
        browser::read(&app, &headers, browser::SESSION).ok_or_else(ApiError::unauthorized)?;
    let session = app.store.renew_browser(token).await?;
    answer(&app, &session, token).await
}

/// サインアウト
async fn end(State(App(app)): State<App>, headers: HeaderMap) -> Result<Response, ApiError> {
    from_the_page(&app, &headers)?;
    if let Some(token) = browser::read(&app, &headers, browser::SESSION) {
        app.store.revoke(token).await?;
    }
    let mut response = axum::Json(Success::new(Done {})).into_response();
    write_session(&app, &mut response, "", 0)?;
    Ok(response)
}

/// ログインしているブラウザ。承認されていなくてもよい
fn browser_of(session: Session) -> Result<Session, ApiError> {
    match session.is_browser {
        true => Ok(session),
        false => Err(StoreError::NotAllowed("only a browser can do this").into()),
    }
}

/// 承認されたかを見る。クッキーの期限は延びない
async fn view(State(App(app)): State<App>, Watcher { session, .. }: Watcher) -> Reply<LoginState> {
    let session = browser_of(session)?;
    reply(describe(&app, &session).await?)
}

#[derive(Serialize)]
struct Challenge {
    nonce: String,
    /// 一緒に認めてもらう、サーバの鍵の公開鍵。もう認めてあれば無い
    key: Option<String>,
}

async fn recovery_challenge(
    State(App(app)): State<App>,
    Watcher { session, .. }: Watcher,
) -> Reply<Challenge> {
    let challenge = app.store.recovery_challenge(&browser_of(session)?).await?;
    reply(Challenge {
        nonce: hex::encode(challenge.nonce),
        key: challenge.key.map(|key| hex::encode(key.as_bytes())),
    })
}

/// 復旧鍵を持っている証拠。復旧鍵そのものは送られてこない
#[derive(Deserialize)]
struct Recovery {
    nonce: String,
    signature: String,
    /// サーバの鍵を認める、鍵の一覧の項目
    entry: Option<Value>,
}

fn malformed(what: &str) -> ApiError {
    ApiError::bad_request(format!("{what} is malformed"))
}

fn parse_signature(text: &str) -> Result<[u8; 64], ApiError> {
    URL_SAFE_NO_PAD
        .decode(text)
        .ok()
        .and_then(|signature| signature.try_into().ok())
        .ok_or_else(|| malformed("signature"))
}

fn parse_entry(entry: &Value) -> Result<KeyEntry, ApiError> {
    KeyEntry::from_json(&entry.to_string()).map_err(|_| malformed("entry"))
}

/// 端末の無い人のプロフィールに、新しく認めた鍵を載せる。できなくてもログインは止めず、次のログインでやり直す
async fn carry_keys(app: &Shared, session: &Session) {
    let Some(actor) = &session.principal else {
        return;
    };
    let carried = async {
        let key = app.store.existing_web_key(actor).await?;
        match key.is_some_and(|key| key.is_approved && !key.has_devices) {
            true => app.web.carry_keys(actor).await,
            false => Ok(()),
        }
    };
    if let Err(error) = carried.await {
        tracing::warn!(%error, "could not put the keys into the profile");
    }
}

/// 承認された後の様子
async fn after_approval(app: &Shared, session: &Session) -> Result<LoginState, ApiError> {
    let session = app
        .store
        .session(session.id)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    Ok(describe(app, &session).await?)
}

async fn recover(
    State(App(app)): State<App>,
    Watcher { session, .. }: Watcher,
    Body(request): Body<Recovery>,
) -> Reply<LoginState> {
    let session = browser_of(session)?;
    let nonce = fixed_hex(&request.nonce).ok_or_else(|| malformed("nonce"))?;
    let signature = parse_signature(&request.signature)?;
    let entry = request.entry.as_ref().map(parse_entry).transpose()?;
    app.store
        .approve_with_recovery(
            &session,
            app.public_url.as_str(),
            &nonce,
            &signature,
            entry.as_ref(),
        )
        .await?;
    carry_keys(&app, &session).await;
    reply(after_approval(&app, &session).await?)
}

/// 始めるときに署名してもらう値と、認めてもらう鍵
async fn start_challenge(
    State(App(app)): State<App>,
    Watcher { session, .. }: Watcher,
) -> Reply<Challenge> {
    let challenge = app.store.start_challenge(&browser_of(session)?).await?;
    reply(Challenge {
        nonce: hex::encode(challenge.nonce),
        key: Some(hex::encode(challenge.key.as_bytes())),
    })
}

/// ブラウザが作った②。復旧鍵そのものは送られてこない
#[derive(Deserialize)]
struct Start {
    nonce: String,
    signature: String,
    /// ほかの人にも見える名前
    display_name: String,
    /// 復旧鍵が自分自身を追加する項目
    root: Value,
    /// サーバの鍵を認める項目
    entry: Value,
}

/// アプリを使わずに、ここで始める
async fn start(
    State(App(app)): State<App>,
    Watcher { session, .. }: Watcher,
    Body(request): Body<Start>,
) -> Reply<LoginState> {
    let session = browser_of(session)?;
    let start = WebStart {
        nonce: fixed_hex(&request.nonce).ok_or_else(|| malformed("nonce"))?,
        root: parse_entry(&request.root)?,
        delegation: parse_entry(&request.entry)?,
        signature: parse_signature(&request.signature)?,
    };
    let server = app.public_url.as_str();
    app.web
        .start(&session, server, &start, &request.display_name)
        .await?;
    reply(after_approval(&app, &session).await?)
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn browsers_are_told_apart() {
        let safari = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605 Version/18 Mobile/15E148 Safari/604.1";
        let chrome = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537 Chrome/140.0 Safari/537.36";
        let edge =
            "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537 Chrome/140.0 Safari/537.36 Edg/140.0";
        let firefox = "Mozilla/5.0 (Android 15; Mobile; rv:140.0) Gecko/140.0 Firefox/140.0";
        for (agent, name) in [
            (safari, "Safari (iPhone)"),
            (chrome, "Chrome (Linux)"),
            (edge, "Edge (Windows)"),
            (firefox, "Firefox (Android)"),
            ("curl/8", "Browser"),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::USER_AGENT, HeaderValue::from_static(agent));
            assert_eq!(name_of(&headers), name);
        }
    }
}
