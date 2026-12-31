//! ブラウザで開くログイン画面
//!
//! 端末から受け取った値はフォームの隠し項目で持ち回り、送られるたびに確かめ直す。パスワードでのログインには
//! スクリプトもクッキーも要らない。クッキーは外部の ID プロバイダとパスキーでだけ、スクリプトはパスキーでだけ使う。

use std::fmt::Write;

use axum::Form;
use axum::extract::rejection::{FormRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use super::text::Text;
use super::{App, Shared, account, external, passkeys};
use crate::config::Registration;
use crate::password;
use crate::store::{AuthorizationGrant, StoreError, normalize_email};

/// モバイルで、検証済みのリンクを使えないときの戻り先
const APP_REDIRECT: &str = "com.varubogu.flequit:/callback";

const MAX_STATE: usize = 512;
const MAX_DEVICE_NAME: usize = 100;

/// 端末がログイン画面を開くときに渡す値
#[derive(Clone, Serialize, Deserialize)]
pub struct Authorization {
    redirect_uri: String,
    state: String,
    code_challenge: String,
    code_challenge_method: String,
    device_id: Uuid,
    #[serde(default)]
    device_name: String,
}

impl Authorization {
    /// このサーバが配る画面のためのログイン
    pub fn for_browser(page: &Url, code_challenge: String, name: &str) -> Self {
        Self {
            redirect_uri: page.as_str().into(),
            // コードを換える値はクッキーにだけあり、ほかの人のコードは換えられない。戻ったことを別に確かめなくてよい
            state: String::new(),
            code_challenge,
            code_challenge_method: "S256".into(),
            // ブラウザには何も残さないので、ログインのたびに違う端末になる
            device_id: Uuid::new_v4(),
            device_name: name.into(),
        }
    }

    /// 正しければ、コードを渡す先を返す。違うときは、どこへも戻さずに画面で断る
    ///
    /// `page` は、このサーバが配る画面。配っていなければ、そこへは戻さない。
    fn redirect(&self, page: Option<&Url>) -> Option<Url> {
        let is_challenge = self.code_challenge_method == "S256"
            && self.code_challenge.len() == 43
            && self
                .code_challenge
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
        if !is_challenge || self.state.len() > MAX_STATE {
            return None;
        }
        let url = Url::parse(&self.redirect_uri).ok()?;
        // ループバックのポートは端末がその場で決める（RFC 8252 7.3）。`localhost` は別の所を指しうるので認めない
        let is_loopback = url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
            && url.path() == "/callback"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none();
        (is_loopback || self.redirect_uri == APP_REDIRECT || page == Some(&url)).then_some(url)
    }

    /// `passkey` は、ログインに使ったパスキー
    fn grant(&self, app: &Shared, account: Uuid, passkey: Option<Uuid>) -> AuthorizationGrant {
        let is_browser = app
            .page_url()
            .is_some_and(|page| page.as_str() == self.redirect_uri);
        AuthorizationGrant {
            is_browser,
            passkey,
            account,
            code_challenge: self.code_challenge.clone(),
            device_id: self.device_id,
            device_name: self
                .device_name
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_DEVICE_NAME)
                .collect(),
        }
    }

    fn hidden_fields(&self) -> String {
        hidden(&[
            ("redirect_uri", self.redirect_uri.as_str()),
            ("state", &self.state),
            ("code_challenge", &self.code_challenge),
            ("code_challenge_method", &self.code_challenge_method),
            ("device_id", &self.device_id.to_string()),
            ("device_name", &self.device_name),
        ])
    }

    /// 同じ値のまま `path` の画面へ移るリンク
    pub fn link(&self, path: &str) -> String {
        escape(&self.address(path))
    }

    pub fn address(&self, path: &str) -> String {
        let mut url = Url::parse("http://unused").expect("a constant URL");
        url.query_pairs_mut()
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("state", &self.state)
            .append_pair("code_challenge", &self.code_challenge)
            .append_pair("code_challenge_method", &self.code_challenge_method)
            .append_pair("device_id", &self.device_id.to_string())
            .append_pair("device_name", &self.device_name);
        format!("{path}?{}", url.query().unwrap_or_default())
    }
}

fn hidden(fields: &[(&str, &str)]) -> String {
    let mut html = String::new();
    for (name, value) in fields {
        let _ = write!(
            html,
            r#"<input type="hidden" name="{name}" value="{}">"#,
            escape(value)
        );
    }
    html
}

impl Shared {
    /// 決めた所へだけ戻るログインか
    fn leads_back(&self, authorization: &Authorization) -> bool {
        authorization.redirect(self.page_url()).is_some()
    }
}

/// ログインした後に進む所
#[derive(Clone, Serialize, Deserialize)]
pub enum Destination {
    /// 認可コードを持ってアプリへ戻る
    App(Authorization),
    /// アカウントのページ
    Account,
}

/// フォームの隠し項目にした [`Destination`]
#[derive(Deserialize)]
pub struct DestinationFields {
    #[serde(default)]
    destination: String,
    #[serde(flatten)]
    authorization: Option<Authorization>,
}

impl DestinationFields {
    /// 正しくなければ `None`。画面で断る
    pub fn read(self, app: &Shared) -> Option<Destination> {
        match (&*self.destination, self.authorization) {
            ("account", None) => Some(Destination::Account),
            ("", Some(authorization)) if app.leads_back(&authorization) => {
                Some(Destination::App(authorization))
            }
            _ => None,
        }
    }
}

impl Destination {
    pub fn hidden_fields(&self) -> String {
        match self {
            Self::App(authorization) => authorization.hidden_fields(),
            Self::Account => hidden(&[("destination", "account")]),
        }
    }

    /// ログインし終えた人を送り出す
    pub async fn arrive(
        &self,
        app: &Shared,
        text: &Text,
        account: Uuid,
    ) -> Result<Response, StoreError> {
        self.arrive_with(app, text, account, None).await
    }

    /// `passkey` でログインし終えた人を送り出す
    pub async fn arrive_with(
        &self,
        app: &Shared,
        text: &Text,
        account: Uuid,
        passkey: Option<Uuid>,
    ) -> Result<Response, StoreError> {
        match self {
            Self::App(authorization) => {
                // 預けている間に変わることは無いが、確かめた先にだけ戻す
                let redirect = authorization
                    .redirect(app.page_url())
                    .ok_or_else(|| StoreError::Corrupt("a login leads nowhere".into()))?;
                let grant = authorization.grant(app, account, passkey);
                let code = app.store.create_authorization_code(&grant).await?;
                Ok(return_to_app(text, redirect, &code, &authorization.state))
            }
            Self::Account => account::open(app, account).await,
        }
    }
}

pub async fn login_form(
    State(App(app)): State<App>,
    headers: HeaderMap,
    query: Result<Query<Authorization>, QueryRejection>,
) -> Response {
    let text = Text::of(&headers);
    match query {
        Ok(Query(authorization)) if app.leads_back(&authorization) => {
            login_page(text, &app, &Destination::App(authorization), "", None)
        }
        _ => refused(text),
    }
}

#[derive(Deserialize)]
pub struct LoginFields {
    email: String,
    password: String,
    #[serde(flatten)]
    destination: DestinationFields,
}

pub async fn login(
    State(App(app)): State<App>,
    headers: HeaderMap,
    form: Result<Form<LoginFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    let Some(fields) = accept(&app, &headers, form) else {
        return refused(text);
    };
    let Some(destination) = fields
        .destination
        .read(&app)
        .filter(|_| app.login.has_passwords)
    else {
        return refused(text);
    };
    let outcome = async {
        let email = normalize_email(&fields.email).ok_or(StoreError::BadCredentials)?;
        app.store.begin_attempt(&email).await?;
        let account = app.store.login_account(&email).await?;
        let stored = account
            .as_ref()
            .map(|account| account.password_hash.clone());
        let is_right = fields.password.chars().count() <= password::MAX_LENGTH
            && app
                .passwords
                .verify(fields.password.clone(), stored)
                .await?;
        let account = account
            .filter(|_| is_right)
            .ok_or(StoreError::BadCredentials)?;
        app.store.clear_attempts(&email).await?;
        destination.arrive(&app, text, account.id).await
    }
    .await;
    match outcome {
        Ok(response) => response,
        Err(error) => {
            let message = describe(text, error, text.wrong_login);
            login_page(text, &app, &destination, &fields.email, Some(message))
        }
    }
}

/// メールアドレスとパスワードで登録できる
fn can_register(app: &Shared) -> bool {
    app.login.has_passwords && app.login.registration != Registration::Closed
}

pub async fn register_form(
    State(App(app)): State<App>,
    headers: HeaderMap,
    query: Result<Query<Authorization>, QueryRejection>,
) -> Response {
    let text = Text::of(&headers);
    match query {
        Ok(Query(authorization)) if app.leads_back(&authorization) && can_register(&app) => {
            register_page(text, &app, &authorization, "", "", None)
        }
        _ => refused(text),
    }
}

#[derive(Deserialize)]
pub struct RegisterFields {
    email: String,
    password: String,
    #[serde(default)]
    invite: String,
    #[serde(flatten)]
    authorization: Authorization,
}

pub async fn register(
    State(App(app)): State<App>,
    headers: HeaderMap,
    form: Result<Form<RegisterFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    let Some(fields) = accept(&app, &headers, form) else {
        return refused(text);
    };
    let Some(redirect) = fields.authorization.redirect(app.page_url()) else {
        return refused(text);
    };
    if !can_register(&app) {
        return refused(text);
    }
    let invite = match app.login.registration {
        Registration::Closed => return refused(text),
        Registration::Open => None,
        Registration::Invite => Some(fields.invite.trim()),
    };
    let outcome = async {
        let email = normalize_email(&fields.email)
            .ok_or_else(|| StoreError::Invalid(text.email_malformed.into()))?;
        if !password::is_acceptable(&fields.password) {
            return Err(StoreError::Invalid(text.password_hint.into()));
        }
        let hash = app.passwords.hash(fields.password.clone()).await?;
        let account = app.store.register(&email, &hash, invite).await?;
        app.store
            .create_authorization_code(&fields.authorization.grant(&app, account, None))
            .await
    }
    .await;
    match outcome {
        Ok(code) => return_to_app(text, redirect, &code, &fields.authorization.state),
        Err(error) => register_page(
            text,
            &app,
            &fields.authorization,
            &fields.email,
            &fields.invite,
            Some(describe(text, error, text.wrong_invite)),
        ),
    }
}

#[derive(Deserialize)]
pub struct ResetQuery {
    token: String,
}

pub async fn reset_form(
    State(App(app)): State<App>,
    headers: HeaderMap,
    query: Result<Query<ResetQuery>, QueryRejection>,
) -> Response {
    let text = Text::of(&headers);
    match query {
        Ok(Query(query)) if app.login.has_passwords => reset_page(text, &query.token, None),
        _ => refused(text),
    }
}

#[derive(Deserialize)]
pub struct ResetFields {
    token: String,
    password: String,
}

pub async fn reset(
    State(App(app)): State<App>,
    headers: HeaderMap,
    form: Result<Form<ResetFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    let Some(fields) = accept(&app, &headers, form).filter(|_| app.login.has_passwords) else {
        return refused(text);
    };
    let outcome = async {
        if !password::is_acceptable(&fields.password) {
            return Err(StoreError::Invalid(text.password_hint.into()));
        }
        let hash = app.passwords.hash(fields.password.clone()).await?;
        app.store.reset_password(&fields.token, &hash).await
    }
    .await;
    match outcome {
        Ok(()) => page(
            StatusCode::OK,
            text,
            text.reset_title,
            &format!("<p>{}</p>", text.reset_done),
        ),
        Err(error) => {
            let message = describe(text, error, text.wrong_reset);
            reset_page(text, &fields.token, Some(message))
        }
    }
}

/// 自分の画面から送られたフォームだけを受け取る
pub fn accept<T>(
    app: &Shared,
    headers: &HeaderMap,
    form: Result<Form<T>, FormRejection>,
) -> Option<T> {
    let is_ours = headers
        .get(header::ORIGIN)
        .is_none_or(|origin| *origin == app.public_url.origin().ascii_serialization());
    form.ok().filter(|_| is_ours).map(|Form(fields)| fields)
}

/// コードを持ってアプリへ戻す
///
/// モバイルのアプリは、直前に人の操作が無いと開かないブラウザがある（外部の IdP から戻ったとき等）。画面に
/// ボタンも出し、自動で戻れなくても進めるようにする。
fn return_to_app(text: &Text, mut redirect: Url, code: &str, state: &str) -> Response {
    let is_mobile = redirect.as_str() == APP_REDIRECT;
    redirect
        .query_pairs_mut()
        .append_pair("code", code)
        .append_pair("state", state);
    if !is_mobile {
        return Redirect::to(redirect.as_str()).into_response();
    }
    let link = format!(
        r#"<p>{}</p><p><a class="button" href="{}">{}</a></p>"#,
        text.logged_in,
        escape(redirect.as_str()),
        text.return_to_app
    );
    let mut response = page(StatusCode::OK, text, text.login, &link);
    if let Ok(refresh) = HeaderValue::from_str(&format!("0; url={redirect}")) {
        response.headers_mut().insert(header::REFRESH, refresh);
    }
    response
}

/// 画面に出す失敗。状態と、文
pub type Problem = (StatusCode, String);

pub fn login_page(
    text: &Text,
    app: &Shared,
    destination: &Destination,
    email: &str,
    problem: Option<Problem>,
) -> Response {
    let (status, message) = alert(problem);
    let hidden = destination.hidden_fields();
    let mut ways = external::buttons(text, app, &hidden);
    let passkey = passkeys::login_button(text, app, &hidden);
    ways.push_str(&passkey);
    let password = match app.login.has_passwords {
        true => format!(
            r#"{or}<form method="post" action="/v1/auth/authorize">{hidden}
<label>{email_label}<input type="email" name="email" value="{email}" autocomplete="username" required autofocus></label>
<label>{password_label}<input type="password" name="password" autocomplete="current-password" required></label>
<button>{submit}</button></form>"#,
            or = divider(text, &ways),
            email_label = text.email,
            email = escape(email),
            password_label = text.password,
            submit = text.login,
        ),
        false => String::new(),
    };
    let register = match destination {
        Destination::App(authorization) if can_register(app) => format!(
            r#"<p><a href="{}">{}</a></p>"#,
            authorization.link("/v1/auth/register"),
            text.go_register
        ),
        _ => String::new(),
    };
    let forgot = match app.login.has_passwords {
        true => format!(r#"<p class="note">{}</p>"#, text.forgot),
        false => String::new(),
    };
    let intro = match destination {
        Destination::App(_) => String::new(),
        Destination::Account => format!("<p>{}</p>", text.account_note),
    };
    let body = format!("{intro}{message}{ways}{password}{register}{forgot}");
    if passkey.is_empty() {
        page(status, text, text.login, &body)
    } else {
        page_with_passkeys(app, status, text, text.login, &body)
    }
}

/// パスワードの上に、ほかの方法が並ぶときの区切り
fn divider(text: &Text, ways: &str) -> String {
    match ways {
        "" => String::new(),
        _ => format!(r#"<p class="or">{}</p>"#, text.or),
    }
}

fn register_page(
    text: &Text,
    app: &Shared,
    authorization: &Authorization,
    email: &str,
    invite: &str,
    problem: Option<Problem>,
) -> Response {
    let (status, message) = alert(problem);
    let invite = match app.login.registration {
        Registration::Invite => invite_field(text, invite),
        _ => String::new(),
    };
    let body = format!(
        r#"{message}<form method="post" action="/v1/auth/register">{hidden}
<label>{email_label}<input type="email" name="email" value="{email}" autocomplete="username" required autofocus></label>
{password}{invite}
<button>{submit}</button></form><p><a href="{login}">{go_login}</a></p>"#,
        hidden = authorization.hidden_fields(),
        email_label = text.email,
        email = escape(email),
        password = new_password_field(text, text.password),
        submit = text.register,
        login = authorization.link("/v1/auth/authorize"),
        go_login = text.go_login,
    );
    page(status, text, text.register, &body)
}

pub fn invite_field(text: &Text, invite: &str) -> String {
    format!(
        r#"<label>{}<input type="text" name="invite" value="{}" autocomplete="off" required></label>"#,
        text.invite,
        escape(invite)
    )
}

fn reset_page(text: &Text, token: &str, problem: Option<Problem>) -> Response {
    let (status, message) = alert(problem);
    let body = format!(
        r#"{message}<form method="post" action="/v1/auth/reset-password">
<input type="hidden" name="token" value="{token}">
{password}
<button>{submit}</button></form>"#,
        token = escape(token),
        password = new_password_field(text, text.new_password),
        submit = text.reset_submit,
    );
    page(status, text, text.reset_title, &body)
}

pub fn new_password_field(text: &Text, label: &str) -> String {
    format!(
        r#"<label>{label}<input type="password" name="password" autocomplete="new-password" minlength="{}" maxlength="{}" required></label><p class="note">{}</p>"#,
        password::MIN_LENGTH,
        password::MAX_LENGTH,
        text.password_hint
    )
}

/// 失敗を画面の言葉にする。`credentials` は、入力した値が違うときの文
pub fn describe(text: &Text, error: StoreError, credentials: &str) -> Problem {
    match error {
        StoreError::BadCredentials => (StatusCode::UNAUTHORIZED, credentials.to_string()),
        StoreError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
        StoreError::AlreadyInUse("email") => (StatusCode::CONFLICT, text.email_taken.to_string()),
        StoreError::AlreadyInUse(_) => (StatusCode::CONFLICT, text.login_taken.to_string()),
        StoreError::TooManyAttempts(wait) => (
            StatusCode::TOO_MANY_REQUESTS,
            text.wait
                .replace("{minutes}", &wait.as_secs().div_ceil(60).max(1).to_string()),
        ),
        other => {
            tracing::error!(error = %other, "login page failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                text.server_error.to_string(),
            )
        }
    }
}

/// 画面の状態と、失敗の文の囲み
pub fn alert(problem: Option<Problem>) -> (StatusCode, String) {
    match problem {
        None => (StatusCode::OK, String::new()),
        Some((status, message)) => (
            status,
            format!(r#"<p class="error" role="alert">{}</p>"#, escape(&message)),
        ),
    }
}

pub fn refused(text: &Text) -> Response {
    page(
        StatusCode::BAD_REQUEST,
        text,
        text.refused_title,
        &format!("<p>{}</p>", text.refused),
    )
}

const STYLE: &str = "\
:root{color-scheme:light dark}\
body{font:16px/1.6 system-ui,sans-serif;max-width:22rem;margin:12vh auto;padding:0 1rem}\
h1{font-size:1.4rem}\
label{display:block;margin-top:1rem}\
input{display:block;box-sizing:border-box;width:100%;font:inherit;padding:.5rem;margin-top:.25rem}\
input[type=checkbox]{display:inline;width:auto;margin:0 .5rem 0 0}\
button{font:inherit;width:100%;padding:.6rem;margin-top:1.5rem}\
.button{display:block;padding:.6rem;text-align:center;border:1px solid;border-radius:4px}\
.or{text-align:center;margin:1.5rem 0 0}\
ul{list-style:none;padding:0}\
li{display:flex;gap:1rem;align-items:center;justify-content:space-between;margin-top:.5rem;overflow-wrap:anywhere}\
li form{flex:none}li button{width:auto;margin:0;padding:.3rem .8rem}\
h2{font-size:1.1rem;margin-top:2rem}\
.note{font-size:.85rem;opacity:.75}\
.error{border-left:4px solid #c62828;padding-left:.75rem}";

pub fn page(status: StatusCode, text: &Text, title: &str, body: &str) -> Response {
    render(status, text, title, body, "", "")
}

/// パスキーのスクリプト 1 つだけを動かせる画面
pub fn page_with_passkeys(
    app: &Shared,
    status: StatusCode,
    text: &Text,
    title: &str,
    body: &str,
) -> Response {
    let script = format!("{}{}", app.public_url, passkeys::SCRIPT_PATH);
    let policy = format!("; script-src {script}; connect-src 'self'");
    let tag = format!(
        r#"<script src="/{}" defer></script>"#,
        passkeys::SCRIPT_PATH
    );
    render(status, text, title, body, &policy, &tag)
}

fn render(
    status: StatusCode,
    text: &Text,
    title: &str,
    body: &str,
    extra_policy: &str,
    script: &str,
) -> Response {
    let html = format!(
        r#"<!DOCTYPE html><html lang="{lang}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title} - Flequit</title><style>{STYLE}</style>{script}</head><body><h1>{title}</h1>{body}</body></html>"#,
        lang = text.lang
    );
    // `form-action` は指定しない。送信の後に端末（ループバック）へ戻るのを止めるブラウザがあるため
    let policy = format!(
        "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'{extra_policy}"
    );
    let mut response = (status, Html(html)).into_response();
    if let Ok(policy) = HeaderValue::from_str(&policy) {
        response
            .headers_mut()
            .insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    response
}

pub fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn authorization(redirect_uri: &str) -> Authorization {
        Authorization {
            redirect_uri: redirect_uri.into(),
            state: "state".into(),
            code_challenge: "a".repeat(43),
            code_challenge_method: "S256".into(),
            device_id: Uuid::new_v4(),
            device_name: String::new(),
        }
    }

    #[test]
    fn codes_only_go_back_to_the_app() {
        for good in [
            "http://127.0.0.1:49152/callback",
            "http://[::1]:49152/callback",
            APP_REDIRECT,
        ] {
            assert!(authorization(good).redirect(None).is_some(), "{good}");
        }
        for bad in [
            "https://evil.example/callback",
            "http://127.0.0.1.evil.example/callback",
            "http://127.0.0.1@evil.example/callback",
            "http://user@127.0.0.1:1/callback",
            "http://localhost:49152/callback",
            "http://127.0.0.1:49152/other",
            "http://127.0.0.1:49152/callback?x=1",
            "com.varubogu.flequit:/other",
            "javascript:alert(1)",
            "https://sync.example/app/",
            "",
        ] {
            assert!(authorization(bad).redirect(None).is_none(), "{bad}");
        }
        let page = Url::parse("https://sync.example/app/").unwrap();
        assert!(authorization(page.as_str()).redirect(Some(&page)).is_some());
        for near in [
            "https://sync.example/app",
            "https://sync.example/app/?x=1",
            "https://sync.example/app/other",
            "https://evil.example/app/",
            "http://sync.example/app/",
        ] {
            assert!(
                authorization(near).redirect(Some(&page)).is_none(),
                "{near}"
            );
        }
    }

    #[test]
    fn a_plain_challenge_is_refused() {
        let mut plain = authorization(APP_REDIRECT);
        plain.code_challenge_method = "plain".into();
        assert!(plain.redirect(None).is_none());
        let mut short = authorization(APP_REDIRECT);
        short.code_challenge.pop();
        assert!(short.redirect(None).is_none());
    }

    #[test]
    fn values_cannot_break_out_of_the_page() {
        let mut hostile = authorization(APP_REDIRECT);
        hostile.state = r#""><script>alert('x')</script>"#.into();
        for html in [hostile.hidden_fields(), hostile.link("/x")] {
            assert!(!html.contains("<script"), "{html}");
        }
    }
}
