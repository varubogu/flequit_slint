//! 外部の ID プロバイダでのログイン

use std::fmt::Write;
use std::time::Duration;

use axum::Form;
use axum::extract::rejection::{FormRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use super::browser::Browser;
use super::pages::{
    Destination, DestinationFields, Problem, accept, alert, describe, escape, invite_field,
    login_page, page, refused,
};
use super::text::Text;
use super::{App, Shared, account};
use crate::config::Registration;
use crate::providers::{Attempt, Provider, ProviderError};
use crate::secret::random_token;
use crate::store::{Identity, Purpose, StoreError};

/// ID プロバイダから戻ってくるまでと、アカウントを作るかを決めるまでの時間
const PATIENCE: Duration = Duration::from_secs(10 * 60);

/// ID プロバイダへ送り出したログイン
#[derive(Serialize, Deserialize)]
struct Departure {
    provider: String,
    goal: Goal,
    browser: String,
    verifier: String,
    nonce: String,
}

#[derive(Serialize, Deserialize)]
pub enum Goal {
    LogIn(Destination),
    /// 開いているアカウントに足す
    AddTo(Uuid),
}

/// まだアカウントの無い人
#[derive(Serialize, Deserialize)]
struct Newcomer {
    provider: String,
    identity: Identity,
    destination: Destination,
    browser: String,
}

/// ログイン画面に並べるボタン
pub fn buttons(text: &Text, app: &Shared, hidden: &str) -> String {
    let mut html = String::new();
    for provider in app.providers.all() {
        let _ = write!(
            html,
            r#"<form method="post" action="/v1/auth/external/{}">{hidden}<button>{}</button></form>"#,
            provider.name,
            escape(&text.continue_with.replace("{provider}", &provider.label))
        );
    }
    html
}

fn redirect_uri(app: &Shared, provider: &Provider) -> Result<Url, StoreError> {
    app.public_url
        .join(&format!("v1/auth/callback/{}", provider.name))
        .map_err(|error| StoreError::Configuration(format!("public_url: {error}")))
}

enum Failure {
    Store(StoreError),
    Provider(ProviderError),
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<ProviderError> for Failure {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error)
    }
}

impl Failure {
    fn describe(self, text: &Text, provider: &Provider) -> Problem {
        let error = match self {
            Self::Store(error) => return describe(text, error, text.login_expired),
            Self::Provider(error) => error,
        };
        tracing::warn!(%error, provider = %provider.name, "a login at an identity provider failed");
        let (status, message) = match error {
            ProviderError::Refused(_) => (StatusCode::UNAUTHORIZED, text.provider_refused),
            _ => (StatusCode::BAD_GATEWAY, text.provider_failed),
        };
        (status, message.replace("{provider}", &provider.label))
    }
}

pub async fn start(
    State(App(app)): State<App>,
    Path(name): Path<String>,
    headers: HeaderMap,
    form: Result<Form<DestinationFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    let destination = accept(&app, &headers, form).and_then(|fields| fields.read(&app));
    let (Some(provider), Some(destination)) = (app.providers.named(&name), destination) else {
        return refused(text);
    };
    match depart(&app, &headers, provider, Goal::LogIn(destination.clone())).await {
        Ok(response) => response,
        Err(problem) => login_page(text, &app, &destination, "", Some(problem)),
    }
}

/// ブラウザを `provider` へ送り出す
pub async fn depart(
    app: &Shared,
    headers: &HeaderMap,
    provider: &Provider,
    goal: Goal,
) -> Result<Response, Problem> {
    let result: Result<Response, Failure> = async {
        let browser = Browser::starting(app, headers);
        let departure = Departure {
            provider: provider.name.clone(),
            browser: browser.mark(),
            verifier: random_token(),
            nonce: random_token(),
            goal,
        };
        let state = app
            .store
            .hand_out(Purpose::ExternalLogin, &departure, PATIENCE)
            .await?;
        let redirect_uri = redirect_uri(app, provider)?;
        let url = app
            .providers
            .authorization_url(provider, departure.attempt(&redirect_uri), &state)
            .await?;
        let mut response = Redirect::to(url.as_str()).into_response();
        browser.remember(app, &mut response)?;
        Ok(response)
    }
    .await;
    result.map_err(|failure| failure.describe(Text::of(headers), provider))
}

impl Departure {
    fn attempt<'a>(&'a self, redirect_uri: &'a Url) -> Attempt<'a> {
        Attempt {
            redirect_uri,
            verifier: &self.verifier,
            nonce: &self.nonce,
            must_be_fresh: !matches!(self.goal, Goal::LogIn(Destination::App(_))),
        }
    }
}

#[derive(Deserialize)]
pub struct Arrival {
    state: String,
    #[serde(default)]
    code: Option<String>,
    /// 発行者を名乗るプロバイダもある（RFC 9207）
    #[serde(default)]
    iss: Option<String>,
}

/// ID プロバイダから戻ってきた所
pub async fn callback(
    State(App(app)): State<App>,
    Path(name): Path<String>,
    headers: HeaderMap,
    query: Result<Query<Arrival>, QueryRejection>,
) -> Response {
    let text = Text::of(&headers);
    let expired = || {
        page(
            StatusCode::BAD_REQUEST,
            text,
            text.refused_title,
            &format!("<p>{}</p>", text.login_expired),
        )
    };
    let (Ok(Query(arrival)), Some(provider)) = (query, app.providers.named(&name)) else {
        return expired();
    };
    let departure: Departure = match app
        .store
        .take_back(Purpose::ExternalLogin, &arrival.state)
        .await
    {
        Ok(departure) => departure,
        Err(StoreError::BadCredentials) => return expired(),
        Err(error) => {
            let problem = describe(text, error, text.login_expired);
            let (status, message) = alert(Some(problem));
            return page(status, text, text.login, &message);
        }
    };
    // 他人が始めたログインを、この人に終わらせない
    let is_same_browser = Browser::returning(&app, &headers)
        .is_some_and(|browser| browser.mark() == departure.browser);
    if !is_same_browser || departure.provider != provider.name {
        return expired();
    }
    let identified: Result<Identity, Failure> = async {
        let is_from_provider = arrival
            .iss
            .as_deref()
            .is_none_or(|iss| iss == provider.issuer());
        // 本人がやめたときも、コードは付かない
        let code = arrival
            .code
            .as_deref()
            .filter(|_| is_from_provider)
            .ok_or_else(|| ProviderError::Refused("no code".into()))?;
        let redirect_uri = redirect_uri(&app, provider)?;
        let attempt = departure.attempt(&redirect_uri);
        Ok(app.providers.identify(provider, attempt, code).await?)
    }
    .await;
    match (identified, departure.goal) {
        (Ok(identity), Goal::AddTo(owner)) => {
            let added = async {
                // 待っている間に、ページを閉じられているかもしれない（管理者のサインアウトなど）
                if account::who(&app, &headers).await? != Some(owner) {
                    return Err(StoreError::BadCredentials);
                }
                app.store.add_identity(owner, &identity).await
            };
            let problem = added
                .await
                .err()
                .map(|error| describe(text, error, text.add_expired));
            account::show(&app, &headers, problem).await
        }
        (Err(failure), Goal::AddTo(_)) => {
            let problem = failure.describe(text, provider);
            account::show(&app, &headers, Some(problem)).await
        }
        (Ok(identity), Goal::LogIn(destination)) => {
            match log_in(
                &app,
                text,
                provider,
                identity,
                &destination,
                departure.browser,
            )
            .await
            {
                Ok(response) => response,
                Err(error) => {
                    let problem = describe(text, error, text.login_expired);
                    login_page(text, &app, &destination, "", Some(problem))
                }
            }
        }
        (Err(failure), Goal::LogIn(destination)) => {
            let problem = failure.describe(text, provider);
            login_page(text, &app, &destination, "", Some(problem))
        }
    }
}

async fn log_in(
    app: &Shared,
    text: &Text,
    provider: &Provider,
    identity: Identity,
    destination: &Destination,
    browser: String,
) -> Result<Response, StoreError> {
    if let Some(account) = app.store.account_of(&identity).await? {
        return destination.arrive(app, text, account).await;
    }
    // アカウントは、黙って作らない。前からの人が別のボタンを押しただけのときに、2 つ目ができてしまう。
    // メールアドレスが同じでも結び付けない（確かめていないアドレスを返すプロバイダがあるため）
    let can_register = provider.is_open || app.login.registration != Registration::Closed;
    if !can_register || matches!(destination, Destination::Account) {
        let mut message = fill(text.unknown_identity, provider, &identity);
        if !can_register {
            message.push(' ');
            message.push_str(text.cannot_register);
        }
        let problem = (StatusCode::FORBIDDEN, message);
        return Ok(login_page(text, app, destination, "", Some(problem)));
    }
    let newcomer = Newcomer {
        provider: provider.name.clone(),
        identity,
        destination: destination.clone(),
        browser,
    };
    let token = app
        .store
        .hand_out(Purpose::NewAccount, &newcomer, PATIENCE)
        .await?;
    Ok(newcomer_page(text, app, provider, &newcomer, &token, None))
}

fn fill(sentence: &str, provider: &Provider, identity: &Identity) -> String {
    let name = format!("{} ({})", identity.label, provider.label);
    sentence
        .replace("{provider}", &provider.label)
        .replace("{name}", &name)
}

fn newcomer_page(
    text: &Text,
    app: &Shared,
    provider: &Provider,
    newcomer: &Newcomer,
    token: &str,
    problem: Option<Problem>,
) -> Response {
    let (status, message) = alert(problem);
    let sentence = |sentence| escape(&fill(sentence, provider, &newcomer.identity));
    let invite = match needs_invite(app, provider) {
        true => invite_field(text, ""),
        false => String::new(),
    };
    let body = format!(
        r#"{message}<p>{unknown}</p><p>{link}</p>
<form method="post" action="/v1/auth/external-register"><input type="hidden" name="newcomer" value="{token}">{invite}
<button>{submit}</button></form>"#,
        unknown = sentence(text.unknown_identity),
        link = sentence(text.link_instead),
        token = escape(token),
        submit = text.register,
    );
    page(status, text, text.register, &body)
}

fn needs_invite(app: &Shared, provider: &Provider) -> bool {
    !provider.is_open && app.login.registration != Registration::Open
}

#[derive(Deserialize)]
pub struct NewcomerFields {
    newcomer: String,
    #[serde(default)]
    invite: String,
}

/// アカウントを作ると決めた
pub async fn register(
    State(App(app)): State<App>,
    headers: HeaderMap,
    form: Result<Form<NewcomerFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    let Some(fields) = accept(&app, &headers, form) else {
        return refused(text);
    };
    let newcomer: Newcomer = match app
        .store
        .look_at(Purpose::NewAccount, &fields.newcomer)
        .await
    {
        Ok(newcomer) => newcomer,
        Err(error) => {
            let (status, message) = alert(Some(describe(text, error, text.login_expired)));
            return page(status, text, text.register, &message);
        }
    };
    let is_same_browser = Browser::returning(&app, &headers)
        .is_some_and(|browser| browser.mark() == newcomer.browser);
    let Some(provider) = app
        .providers
        .named(&newcomer.provider)
        .filter(|_| is_same_browser)
    else {
        return refused(text);
    };
    if !provider.is_open && app.login.registration == Registration::Closed {
        return refused(text);
    }
    let invite = needs_invite(&app, provider).then(|| fields.invite.trim());
    let outcome = async {
        let account = app
            .store
            .register_identity(&newcomer.identity, invite)
            .await?;
        app.store
            .discard(Purpose::NewAccount, &fields.newcomer)
            .await?;
        newcomer.destination.arrive(&app, text, account).await
    }
    .await;
    match outcome {
        Ok(response) => response,
        Err(error) => {
            let problem = describe(text, error, text.wrong_invite);
            newcomer_page(
                text,
                &app,
                provider,
                &newcomer,
                &fields.newcomer,
                Some(problem),
            )
        }
    }
}
