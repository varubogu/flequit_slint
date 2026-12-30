//! パスキーでのログインと、パスキーの追加

use std::time::Duration;

use axum::Form;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_sync::api::Success;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::account::{AccountUser, is_ours};
use super::browser::Browser;
use super::error::ApiError;
use super::pages::{DestinationFields, accept, describe, login_page, refused};
use super::text::Text;
use super::{App, Shared, account};
use crate::passkeys::{ALGORITHMS, Login, Registration, RelyingParty};
use crate::store::{Purpose, StoreError};

pub const SCRIPT_PATH: &str = "v1/auth/passkey.js";

/// ブラウザで本人確認をしてもらう時間
const PATIENCE: Duration = Duration::from_secs(5 * 60);

const MAX_NAME: usize = 100;

/// 出した値（challenge）と一緒に預けておくもの
#[derive(Serialize, Deserialize)]
struct Ceremony {
    browser: String,
    /// パスキーを足すアカウント。ログインでは、だれかがまだ分からない
    account: Option<Uuid>,
}

pub async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("passkey.js"),
    )
}

/// ログイン画面のボタン。パスキーを使えないサーバでは空
///
/// スクリプトが、使えるブラウザだと確かめてから見せる。
pub fn login_button(text: &Text, app: &Shared, hidden: &str) -> String {
    if app.passkeys.is_none() {
        return String::new();
    }
    format!(
        r#"<form method="post" action="/v1/auth/passkey" data-passkey="/v1/auth/passkey/options" hidden>{hidden}
<input type="hidden" name="credential"><p class="error" role="alert" hidden>{failed}</p><button>{label}</button></form>"#,
        failed = text.passkey_failed,
        label = text.use_passkey,
    )
}

/// アカウントのページの、パスキーを足すフォーム
pub fn add_form(text: &Text, app: &Shared) -> String {
    if app.passkeys.is_none() {
        return String::new();
    }
    format!(
        r#"<form method="post" action="/account/passkeys" data-passkey="/account/passkeys/options" hidden><h2>{title}</h2>
<label>{name}<input type="text" name="name" maxlength="{MAX_NAME}" required></label>
<input type="hidden" name="credential"><p class="error" role="alert" hidden>{failed}</p><button>{submit}</button></form>"#,
        title = text.add_passkey,
        name = text.passkey_name,
        failed = text.passkey_failed,
        submit = text.add,
    )
}

fn server(app: &Shared) -> Result<&RelyingParty, ApiError> {
    Ok(app.passkeys.as_ref().ok_or(StoreError::NotFound)?)
}

async fn challenge(
    app: &Shared,
    headers: &HeaderMap,
    account: Option<Uuid>,
) -> Result<(Browser, String), StoreError> {
    let browser = Browser::starting(app, headers);
    let ceremony = Ceremony {
        browser: browser.mark(),
        account,
    };
    // 256 ビットの乱数の base64url なので、そのまま確かめる値にする
    let challenge = app
        .store
        .hand_out(Purpose::Passkey, &ceremony, PATIENCE)
        .await?;
    Ok((browser, challenge))
}

fn answer(app: &Shared, browser: &Browser, options: Value) -> Result<Response, ApiError> {
    let mut response = axum::Json(Success::new(options)).into_response();
    browser.remember(app, &mut response)?;
    Ok(response)
}

/// `navigator.credentials.get()` に渡すもの
pub async fn login_options(
    State(App(app)): State<App>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let server = server(&app)?;
    if !is_ours(&app, &headers) {
        return Err(StoreError::NotAllowed("another site").into());
    }
    let (browser, challenge) = challenge(&app, &headers, None).await?;
    let options = json!({
        "challenge": challenge,
        "rpId": server.id,
        "timeout": PATIENCE.as_millis() as u64,
        "userVerification": "required",
    });
    answer(&app, &browser, options)
}

/// `navigator.credentials.create()` に渡すもの
pub async fn add_options(
    State(App(app)): State<App>,
    AccountUser(account): AccountUser,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let server = server(&app)?;
    let name = app.store.name_of(account).await?;
    let methods = app.store.login_methods(account).await?;
    let (browser, challenge) = challenge(&app, &headers, Some(account)).await?;
    let credential = |id: &[u8]| json!({ "type": "public-key", "id": URL_SAFE_NO_PAD.encode(id) });
    let options = json!({
        "challenge": challenge,
        "rp": { "id": server.id, "name": "Flequit" },
        "user": {
            "id": URL_SAFE_NO_PAD.encode(account.as_bytes()),
            "name": name,
            "displayName": name,
        },
        "pubKeyCredParams": ALGORITHMS
            .map(|algorithm| json!({ "type": "public-key", "alg": algorithm })),
        "timeout": PATIENCE.as_millis() as u64,
        "attestation": "none",
        // メールアドレスを入れずに使える形で、本人確認をして作る
        "authenticatorSelection": {
            "residentKey": "required",
            "requireResidentKey": true,
            "userVerification": "required",
        },
        "excludeCredentials": methods
            .passkeys
            .iter()
            .map(|passkey| credential(&passkey.credential_id))
            .collect::<Vec<_>>(),
    });
    answer(&app, &browser, options)
}

/// 預けたものを受け取り、始めたのと同じブラウザであることを確かめる
async fn redeem(
    app: &Shared,
    headers: &HeaderMap,
    challenge: &str,
) -> Result<Option<Uuid>, StoreError> {
    let ceremony: Ceremony = app.store.take_back(Purpose::Passkey, challenge).await?;
    Browser::returning(app, headers)
        .filter(|browser| browser.mark() == ceremony.browser)
        .map(|_| ceremony.account)
        .ok_or(StoreError::BadCredentials)
}

/// 正しくない応答。理由はログにだけ出す
fn wrong(error: impl std::fmt::Display) -> StoreError {
    tracing::warn!(%error, "a passkey was refused");
    StoreError::BadCredentials
}

#[derive(Deserialize)]
pub struct LoginFields {
    credential: String,
    #[serde(flatten)]
    destination: DestinationFields,
}

pub async fn log_in(
    State(App(app)): State<App>,
    headers: HeaderMap,
    form: Result<Form<LoginFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    let Some(fields) = accept(&app, &headers, form) else {
        return refused(text);
    };
    let (Some(destination), Some(server)) = (fields.destination.read(&app), &app.passkeys) else {
        return refused(text);
    };
    let outcome = async {
        let login: Login = serde_json::from_str(&fields.credential).map_err(wrong)?;
        let challenge = login.challenge(server).map_err(wrong)?;
        if redeem(&app, &headers, &challenge).await?.is_some() {
            return Err(wrong("the challenge was for adding a passkey"));
        }
        let id = login.credential_id().map_err(wrong)?;
        let passkey = app
            .store
            .passkey(&id)
            .await?
            .ok_or_else(|| wrong("no account has this passkey"))?;
        let owner = URL_SAFE_NO_PAD.encode(passkey.account.as_bytes());
        if login
            .user_handle
            .as_ref()
            .is_some_and(|user| *user != owner)
        {
            return Err(wrong("the passkey names another account"));
        }
        let counter = login.verify(server, &passkey.public_key).map_err(wrong)?;
        // 端末の間で同期されるパスキーは回数を数えないので、戻っていても断らない
        if counter < passkey.counter {
            tracing::warn!(
                passkey = %passkey.id,
                before = passkey.counter,
                now = counter,
                "the counter of a passkey went back; it may have been copied"
            );
        }
        app.store.note_passkey_use(passkey.id, counter).await?;
        destination
            .arrive_with(&app, text, passkey.account, Some(passkey.id))
            .await
    }
    .await;
    match outcome {
        Ok(response) => response,
        Err(error) => {
            let problem = describe(text, error, text.passkey_failed);
            login_page(text, &app, &destination, "", Some(problem))
        }
    }
}

#[derive(Deserialize)]
pub struct AddFields {
    name: String,
    credential: String,
}

pub async fn add(
    State(App(app)): State<App>,
    AccountUser(owner): AccountUser,
    headers: HeaderMap,
    form: Result<Form<AddFields>, FormRejection>,
) -> Response {
    let text = Text::of(&headers);
    let (Ok(Form(fields)), Some(server)) = (form, &app.passkeys) else {
        return refused(text);
    };
    let name: String = fields
        .name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    let outcome = async {
        let made: Registration = serde_json::from_str(&fields.credential).map_err(wrong)?;
        let challenge = made.challenge(server).map_err(wrong)?;
        if redeem(&app, &headers, &challenge).await? != Some(owner) {
            return Err(wrong("the challenge was for something else"));
        }
        let made = made.verify(server).map_err(wrong)?;
        app.store
            .add_passkey(
                owner,
                &made.credential_id,
                &made.public_key,
                made.counter,
                if name.is_empty() { text.passkey } else { &name },
            )
            .await
    }
    .await;
    let problem = outcome
        .err()
        .map(|error| describe(text, error, text.passkey_failed));
    match problem {
        None => account::back(&app),
        problem => account::show(&app, &headers, problem).await,
    }
}
