//! アカウントのページ。ログイン方法を足す・外す
//!
//! ログインし直してから 5 分だけ使える。アプリのセッションとは別で、ここから置き場は読めない。

use std::fmt::Write;
use std::time::Duration;

use axum::Form;
use axum::extract::rejection::FormRejection;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use uuid::Uuid;

use super::pages::{
    Destination, Problem, alert, describe, escape, login_page, new_password_field, page,
    page_with_passkeys, refused,
};
use super::text::Text;
use super::{App, Shared, browser, external, passkeys};
use crate::config::megabytes;
use crate::password;
use crate::store::{Method, Purpose, StoreError, normalize_email};

const LIFETIME: Duration = Duration::from_secs(5 * 60);

/// ログインし直した人にページを開く
pub async fn open(app: &Shared, account: Uuid) -> Result<Response, StoreError> {
    let token = app
        .store
        .hand_out(Purpose::AccountPage, &account, LIFETIME)
        .await?;
    let mut response = back(app);
    let lifetime = LIFETIME.as_secs() as u32;
    browser::write(app, &mut response, browser::ACCOUNT, &token, lifetime)?;
    Ok(response)
}

/// ページを読み直させる。再読み込みで、同じ操作を繰り返させないため
pub fn back(app: &Shared) -> Response {
    Redirect::to(&format!("{}account", app.public_url)).into_response()
}

/// ページを開いているアカウント
pub async fn who(app: &Shared, headers: &HeaderMap) -> Result<Option<Uuid>, StoreError> {
    let Some(token) = browser::read(app, headers, browser::ACCOUNT) else {
        return Ok(None);
    };
    match app.store.look_at(Purpose::AccountPage, token).await {
        Ok(account) => Ok(Some(account)),
        Err(StoreError::BadCredentials) => Ok(None),
        Err(error) => Err(error),
    }
}

/// このサーバの画面から送られた要求
pub fn is_ours(app: &Shared, headers: &HeaderMap) -> bool {
    headers
        .get(header::ORIGIN)
        .is_some_and(|origin| *origin == app.public_url.origin().ascii_serialization())
}

/// ページを開いている人からの、このサーバの画面での操作
pub struct AccountUser(pub Uuid);

impl FromRequestParts<App> for AccountUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, App(app): &App) -> Result<Self, Response> {
        let text = Text::of(&parts.headers);
        if !is_ours(app, &parts.headers) {
            return Err(refused(text));
        }
        match who(app, &parts.headers).await {
            Ok(Some(account)) => Ok(Self(account)),
            Ok(None) => {
                let problem = (StatusCode::UNAUTHORIZED, text.add_expired.to_string());
                let destination = Destination::Account;
                Err(login_page(text, app, &destination, "", Some(problem)))
            }
            Err(error) => {
                let (status, message) = alert(Some(describe(text, error, text.add_expired)));
                Err(page(status, text, text.account, &message))
            }
        }
    }
}

pub async fn view(State(App(app)): State<App>, headers: HeaderMap) -> Response {
    show(&app, &headers, None).await
}

/// ページ。まだログインし直していなければ、ログイン画面
pub async fn show(app: &Shared, headers: &HeaderMap, problem: Option<Problem>) -> Response {
    let text = Text::of(headers);
    let rendered = async {
        match who(app, headers).await? {
            Some(account) => render(app, text, account, problem).await,
            None => Ok(login_page(text, app, &Destination::Account, "", problem)),
        }
    }
    .await;
    rendered.unwrap_or_else(|error| {
        let (status, message) = alert(Some(describe(text, error, text.add_expired)));
        page(status, text, text.account, &message)
    })
}

async fn render(
    app: &Shared,
    text: &Text,
    account: Uuid,
    problem: Option<Problem>,
) -> Result<Response, StoreError> {
    let (status, message) = alert(problem);
    let methods = app.store.login_methods(account).await?;
    let mut rows = String::new();
    let mut row = |kind: &str, name: &str, action: &str| {
        let _ = write!(
            rows,
            r#"<li><span>{kind}: {name}</span><form method="post" action="/account/{action}"><button aria-label="{remove} {kind}: {name}">{remove}</button></form></li>"#,
            kind = escape(kind),
            name = escape(name),
            remove = text.remove,
        );
    };
    if let Some(email) = &methods.email {
        row(text.password, email, "password/remove");
    }
    for identity in &methods.identities {
        let provider = app
            .providers
            .all()
            .iter()
            .find(|provider| provider.issuer() == identity.issuer);
        let kind = provider.map_or(&*identity.issuer, |provider| &*provider.label);
        let action = format!("identities/{}/remove", identity.id);
        row(kind, &identity.label, &action);
    }
    for passkey in &methods.passkeys {
        let action = format!("passkeys/{}/remove", passkey.id);
        row(text.passkey, &passkey.name, &action);
    }
    let mut additions = String::new();
    for provider in app.providers.all() {
        let _ = write!(
            additions,
            r#"<form method="post" action="/account/providers/{}"><button>{}</button></form>"#,
            provider.name,
            escape(&text.add_provider.replace("{provider}", &provider.label))
        );
    }
    let passkey = passkeys::add_form(text, app);
    if let Some(email) = methods.email.as_deref().filter(|_| app.login.has_passwords) {
        let _ = write!(
            additions,
            r#"<h2>{title}</h2><form method="post" action="/account/email">
<label>{label}<input type="email" name="email" value="{email}" autocomplete="email" required></label>
<p class="note">{note}</p><button>{title}</button></form>"#,
            title = text.change_email,
            label = text.email,
            email = escape(email),
            note = text.change_email_note,
        );
    }
    if app.login.has_passwords {
        let title = match methods.email {
            Some(_) => text.change_password,
            None => text.set_password,
        };
        let _ = write!(
            additions,
            r#"<h2>{title}</h2><form method="post" action="/account/password">
<label>{label}<input type="email" name="email" value="{email}" autocomplete="username" {lock} required></label>
{password}<button>{title}</button></form>"#,
            label = text.email,
            // アドレスだけを変える欄が別にある
            lock = if methods.email.is_some() {
                "readonly"
            } else {
                ""
            },
            email = escape(methods.email.as_deref().unwrap_or_default()),
            password = new_password_field(text, text.new_password),
        );
    }
    let used = megabytes(app.store.stored_bytes(account).await?);
    let storage = match app.store.storage_limit() {
        Some(limit) => text.storage_of.replace("{limit}", &megabytes(limit)),
        None => text.storage.to_string(),
    }
    .replace("{used}", &used);
    let deletion = deletion_form(text, app.store.shared_projects(account).await?);
    let body = format!(
        r#"{message}<p class="note">{time}</p><p>{storage}</p><h2>{title}</h2><ul>{rows}</ul>{additions}{passkey}
<form method="post" action="/account/leave"><button>{leave}</button></form>{deletion}"#,
        time = text.account_time,
        title = text.methods,
        leave = text.log_out,
    );
    Ok(if passkey.is_empty() {
        page(status, text, text.account, &body)
    } else {
        page_with_passkeys(app, status, text, text.account, &body)
    })
}

fn deletion_form(text: &Text, shared_projects: usize) -> String {
    let form = match shared_projects {
        0 => format!(
            r#"<form method="post" action="/account/delete">
<label><input type="checkbox" name="confirm" value="yes" required>{}</label><button>{}</button></form>"#,
            text.delete_confirm, text.delete_account
        ),
        count => format!("<p>{}</p>", shared_note(text, count)),
    };
    format!(
        r#"<h2>{}</h2><p class="note">{}</p>{form}"#,
        text.delete_account, text.delete_note
    )
}

fn shared_note(text: &Text, count: usize) -> String {
    text.delete_shared.replace("{count}", &count.to_string())
}

#[derive(Deserialize)]
pub struct DeletionFields {
    #[serde(default)]
    confirm: String,
}

/// アカウントを消す。ほかの人が参加しているプロジェクトを所有している間は断る
pub async fn delete(
    State(App(app)): State<App>,
    AccountUser(account): AccountUser,
    headers: HeaderMap,
    form: Result<Form<DeletionFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    if form.is_ok_and(|Form(fields)| fields.confirm != "yes") {
        let problem = (StatusCode::BAD_REQUEST, text.delete_unconfirmed.to_string());
        return show(&app, &headers, Some(problem)).await;
    }
    let result = async {
        app.store.delete_account(account, false).await?;
        let body = format!("<p>{}</p>", text.deleted);
        let mut response = page(StatusCode::OK, text, text.deleted_title, &body);
        browser::write(&app, &mut response, browser::ACCOUNT, "", 0)?;
        Ok(response)
    }
    .await;
    let problem = match result {
        Ok(response) => return response,
        // 理由と件数は、ページの中に出ている
        Err(StoreError::NotAllowed(_)) => match app.store.shared_projects(account).await {
            Ok(count) => (StatusCode::CONFLICT, shared_note(text, count)),
            Err(error) => describe(text, error, text.add_expired),
        },
        Err(error) => describe(text, error, text.add_expired),
    };
    show(&app, &headers, Some(problem)).await
}

pub async fn leave(
    State(App(app)): State<App>,
    _: AccountUser,
    headers: HeaderMap,
) -> Result<Response, super::error::ApiError> {
    if let Some(token) = browser::read(&app, &headers, browser::ACCOUNT) {
        app.store.discard(Purpose::AccountPage, token).await?;
    }
    let mut response = back(&app);
    browser::write(&app, &mut response, browser::ACCOUNT, "", 0)?;
    Ok(response)
}

/// 操作の結果。うまくいけばページを読み直させ、だめなら理由と一緒に出す
async fn finish(app: &Shared, headers: &HeaderMap, result: Result<(), StoreError>) -> Response {
    let text = Text::of(headers);
    let problem = match result {
        Ok(()) => return back(app),
        Err(StoreError::NotAllowed(_)) => (StatusCode::CONFLICT, text.last_method.to_string()),
        Err(error) => describe(text, error, text.add_expired),
    };
    show(app, headers, Some(problem)).await
}

#[derive(Deserialize)]
pub struct PasswordFields {
    email: String,
    password: String,
}

pub async fn set_password(
    State(App(app)): State<App>,
    AccountUser(account): AccountUser,
    headers: HeaderMap,
    form: Result<Form<PasswordFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    let Some(fields) = form.ok().filter(|_| app.login.has_passwords) else {
        return refused(text);
    };
    let result = async {
        let email = normalize_email(&fields.email)
            .ok_or_else(|| StoreError::Invalid(text.email_malformed.into()))?;
        if !password::is_acceptable(&fields.password) {
            return Err(StoreError::Invalid(text.password_hint.into()));
        }
        let hash = app.passwords.hash(fields.password.clone()).await?;
        app.store.set_password(account, &email, &hash).await
    }
    .await;
    finish(&app, &headers, result).await
}

#[derive(Deserialize)]
pub struct EmailFields {
    email: String,
}

pub async fn change_email(
    State(App(app)): State<App>,
    AccountUser(account): AccountUser,
    headers: HeaderMap,
    form: Result<Form<EmailFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    let Some(fields) = form.ok().filter(|_| app.login.has_passwords) else {
        return refused(text);
    };
    let result = match normalize_email(&fields.email) {
        Some(email) => app.store.change_email(account, &email).await,
        None => Err(StoreError::Invalid(text.email_malformed.into())),
    };
    match result {
        // パスワードを外した後に、前から開いていた欄を送った
        Err(StoreError::NotAllowed(_)) => refused(text),
        result => finish(&app, &headers, result).await,
    }
}

async fn remove(app: &Shared, headers: &HeaderMap, account: Uuid, method: Method) -> Response {
    let result = app.store.remove_login_method(account, method, &app.usable);
    finish(app, headers, result.await).await
}

pub async fn remove_password(
    State(App(app)): State<App>,
    AccountUser(account): AccountUser,
    headers: HeaderMap,
) -> Response {
    remove(&app, &headers, account, Method::Password).await
}

pub async fn remove_identity(
    State(App(app)): State<App>,
    AccountUser(account): AccountUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    remove(&app, &headers, account, Method::Identity(id)).await
}

pub async fn remove_passkey(
    State(App(app)): State<App>,
    AccountUser(account): AccountUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    remove(&app, &headers, account, Method::Passkey(id)).await
}

pub async fn add_provider(
    State(App(app)): State<App>,
    AccountUser(account): AccountUser,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(provider) = app.providers.named(&name) else {
        return refused(Text::of(&headers));
    };
    let goal = external::Goal::AddTo(account);
    match external::depart(&app, &headers, provider, goal).await {
        Ok(response) => response,
        Err(problem) => show(&app, &headers, Some(problem)).await,
    }
}
