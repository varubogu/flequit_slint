//! HTTP の API とログイン画面（`docs/ja/develop/design/api/api.md`）

mod account;
mod auth;
mod browser;
mod calendar;
mod error;
mod events;
mod external;
mod members;
mod pages;
mod passkeys;
mod spaces;
mod text;
mod token;
mod users;
mod web;
mod web_page;

use std::sync::Arc;
use std::time::Instant;

use axum::extract::{DefaultBodyLimit, FromRequest, Request, State};
use axum::http::{HeaderValue, Method, Uri, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use flequit_sync::api::{SYNC_FORMAT, ServerInfo, Success};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::JoinHandle;
use url::Url;

use crate::calendar::Calendars;
use crate::config::LoginSettings;
use crate::documents::Documents;
use crate::page_files::PageFiles;
use crate::passkeys::RelyingParty;
use crate::password::Passwords;
use crate::providers::Providers;
use crate::store::{Store, StoreError, UsableMethods};
use crate::web::Web;

use error::ApiError;
use events::Connections;
use token::AccessTokens;

/// 要求の本体の上限
const BODY_LIMIT: usize = 1024 * 1024;

/// 荷を送る要求の本体の上限。端末は小さく分けて送るが、荷 1 つは分けられないので大きめにする
const ITEMS_BODY_LIMIT: usize = 64 * 1024 * 1024;

/// 要求を処理するときに使うもの
#[derive(Clone)]
struct App(Arc<Shared>);

struct Shared {
    store: Store,
    public_url: Url,
    login: LoginSettings,
    providers: Providers,
    /// 公開 URL が IP アドレスなら無い
    passkeys: Option<RelyingParty>,
    /// 設定にある方法。最後の 1 つを外させないために使う
    usable: UsableMethods,
    tokens: AccessTokens,
    passwords: Passwords,
    connections: Arc<Connections>,
    calendars: Calendars,
    web: Web,
    page: Option<Page>,
    delivery: JoinHandle<()>,
}

/// ブラウザの画面
struct Page {
    files: PageFiles,
    /// 画面の場所。ログインした後、ここへ戻る
    url: Url,
}

impl Shared {
    fn page_url(&self) -> Option<&Url> {
        self.page.as_ref().map(|page| &page.url)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.delivery.abort();
    }
}

/// `store` を使って応答するサーバ。`page`: ブラウザの画面。あれば配り、ブラウザからの読み書きも受け付ける
pub async fn router(
    store: Store,
    public_url: Url,
    login: LoginSettings,
    page: Option<PageFiles>,
) -> Result<Router, StoreError> {
    let connections = Arc::new(Connections::default());
    let delivery = tokio::spawn(events::deliver(
        Arc::clone(&connections),
        store.clone(),
        store.notices(),
        store.relay_notices().await?,
    ));
    let usable = UsableMethods {
        has_passwords: login.has_passwords,
        issuers: login
            .providers
            .iter()
            .map(|provider| provider.issuer().to_string())
            .collect(),
        has_passkeys: RelyingParty::of(&public_url).is_some(),
    };
    let locked_out = store.locked_out(&usable).await?;
    if locked_out > 0 {
        tracing::warn!(
            accounts = locked_out,
            "accounts have no way to log in that the configuration still offers"
        );
    }
    // 組み立てた文書は大きいので、使う所の間で共有する
    let documents = Documents::new(store.clone());
    let web = match page {
        Some(_) => web::routes().merge(web_page::routes()),
        None => Router::new(),
    };
    let page = match page {
        Some(files) => Some(Page {
            files,
            url: public_url
                .join(web_page::PATH)
                .map_err(|e| StoreError::Configuration(format!("public_url: {e}")))?,
        }),
        None => None,
    };
    let app = App(Arc::new(Shared {
        tokens: AccessTokens::new(store.token_key().await?, &public_url),
        passwords: Passwords::new()?,
        calendars: Calendars::new(store.clone(), documents.clone()),
        web: Web::new(store.clone(), documents),
        store,
        providers: Providers::new(login.providers.clone()),
        passkeys: RelyingParty::of(&public_url),
        usable,
        public_url,
        login,
        connections,
        page,
        delivery,
    }));
    Ok(web
        .route("/v1/server", get(server))
        .route("/v1/auth/methods", get(auth::methods))
        .route(
            "/v1/auth/authorize",
            get(pages::login_form).post(pages::login),
        )
        .route(
            "/v1/auth/register",
            get(pages::register_form).post(pages::register),
        )
        .route(
            "/v1/auth/reset-password",
            get(pages::reset_form).post(pages::reset),
        )
        .route("/v1/auth/external/{provider}", post(external::start))
        .route("/v1/auth/callback/{provider}", get(external::callback))
        .route("/v1/auth/external-register", post(external::register))
        .route("/v1/auth/passkey.js", get(passkeys::script))
        .route("/v1/auth/passkey", post(passkeys::log_in))
        .route("/v1/auth/passkey/options", post(passkeys::login_options))
        .route("/account", get(account::view))
        .route("/account/leave", post(account::leave))
        .route("/account/email", post(account::change_email))
        .route("/account/delete", post(account::delete))
        .route("/account/password", post(account::set_password))
        .route("/account/password/remove", post(account::remove_password))
        .route("/account/providers/{provider}", post(account::add_provider))
        .route(
            "/account/identities/{id}/remove",
            post(account::remove_identity),
        )
        .route("/account/passkeys", post(passkeys::add))
        .route("/account/passkeys/options", post(passkeys::add_options))
        .route(
            "/account/passkeys/{id}/remove",
            post(account::remove_passkey),
        )
        .route("/v1/auth/token", post(auth::token))
        .route("/v1/auth/revoke", post(auth::revoke))
        .route("/v1/auth/sessions", get(auth::sessions))
        .route("/v1/auth/sessions/{id}", delete(auth::end_session))
        .route("/v1/users/challenge", post(users::challenge))
        .route("/v1/users/link", post(users::link))
        .route("/v1/users/me", get(users::me))
        .route("/v1/users/me/keys", get(users::keys).post(users::add_keys))
        .route(
            "/v1/users/{user_id}/{root}/keys",
            get(members::keys).post(members::add_keys),
        )
        .route(
            "/v1/device-requests",
            get(users::device_requests).post(users::request_approval),
        )
        .route(
            "/v1/device-requests/{id}",
            delete(users::remove_device_request),
        )
        .route("/v1/sync/status", post(spaces::status))
        .route("/v1/sync/events", get(events::events))
        .route("/v1/spaces", post(spaces::create))
        .route("/v1/spaces/{id}", delete(spaces::remove))
        .route(
            "/v1/spaces/{id}/items",
            get(spaces::items)
                .post(spaces::push)
                .layer(DefaultBodyLimit::max(ITEMS_BODY_LIMIT)),
        )
        .route(
            "/v1/spaces/{id}/access",
            get(spaces::access_lists).post(spaces::put_access),
        )
        .route(
            "/v1/spaces/{id}/key-wraps",
            get(spaces::key_wraps).post(spaces::add_key_wraps),
        )
        .route(
            "/v1/spaces/{id}/mode-change",
            get(spaces::mode_change).post(spaces::change_mode),
        )
        .route(
            "/v1/spaces/{id}/leave",
            post(spaces::leave).layer(DefaultBodyLimit::max(ITEMS_BODY_LIMIT)),
        )
        .route(
            "/v1/spaces/{id}/member-requests",
            get(members::requests).post(members::ask_to_join),
        )
        .route(
            "/v1/spaces/{id}/member-requests/{user_id}/{root}",
            delete(members::remove_request),
        )
        .route(
            "/v1/calendar-feeds",
            get(calendar::list).post(calendar::create),
        )
        .route(
            "/v1/calendar-feeds/{id}",
            put(calendar::change).delete(calendar::remove),
        )
        .route("/v1/calendar-feeds/{id}/rotate", post(calendar::rotate))
        .route("/calendar/{file}", get(calendar::fetch))
        .fallback(async || ApiError::from(StoreError::NotFound))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn(finish))
        .with_state(app))
}

/// 応答をどこにも残させず、要求を記録する。URL の秘密（`?` より後と、予定表のトークン）は記録しない
async fn finish(method: Method, uri: Uri, request: Request, next: Next) -> Response {
    let started = Instant::now();
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // パスワードの再設定の URL などを、ほかのサイトへ渡さない
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("same-origin"));
    tracing::info!(
        %method,
        path = calendar::without_token(uri.path()),
        status = response.status().as_u16(),
        elapsed_ms = started.elapsed().as_millis() as u64,
    );
    response
}

type Reply<T> = Result<Json<Success<T>>, ApiError>;

fn reply<T: Serialize>(data: T) -> Reply<T> {
    Ok(Json(Success::new(data)))
}

/// JSON の本体。読めなければ、ほかの失敗と同じ形で返す
struct Body<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        match Json::from_request(request, state).await {
            Ok(Json(body)) => Ok(Self(body)),
            Err(rejection) => Err(ApiError::invalid(rejection.status(), rejection.body_text())),
        }
    }
}

async fn server(State(App(app)): State<App>) -> Reply<ServerInfo> {
    reply(ServerInfo {
        sync_format: SYNC_FORMAT,
        content: app.store.content().await?.content,
        registration: app.login.registration.as_str().into(),
    })
}
