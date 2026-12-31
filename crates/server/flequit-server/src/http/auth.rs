//! トークンとセッション

use std::time::Duration;

use axum::extract::{FromRequestParts, Path, State};
use axum::http::header;
use axum::http::request::Parts;
use flequit_sync::Principal;
use flequit_sync::api::{Done, RevokeRequest, TokenRequest, Tokens};
use flequit_web_api::{Login, Logins};
use serde::Serialize;
use uuid::Uuid;

use super::error::ApiError;
use super::{App, Body, Reply, reply, token};
use crate::store::{Client, IssuedTokens, Session, Store, StoreError};

/// ログインしていて、②の鍵の一覧で認められている端末。置き場を読み書きできるのはこれだけ
pub struct Approved(pub Principal);

impl FromRequestParts<App> for Approved {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &App) -> Result<Self, ApiError> {
        let LoggedIn(session) = LoggedIn::from_request_parts(parts, state).await?;
        approved(&session).map(Self)
    }
}

fn approved(session: &Session) -> Result<Principal, ApiError> {
    session
        .principal
        .filter(|_| session.is_approved)
        .ok_or_else(|| StoreError::DeviceNotApproved.into())
}

/// 置き場に書く [`Approved`] の端末。`store` で書いたことは、この端末自身には通知しない
pub struct Writer {
    pub actor: Principal,
    pub store: Store,
}

impl FromRequestParts<App> for Writer {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &App) -> Result<Self, ApiError> {
        let LoggedIn(session) = LoggedIn::from_request_parts(parts, state).await?;
        Ok(Self {
            actor: approved(&session)?,
            store: state.0.store.acting_in(session.id),
        })
    }
}

/// ログインしている端末。アクセストークンが正しく、セッションが続いていることを要求ごとに確かめる
///
/// セッションも見るので、サインアウトは 15 分を待たずに効く。ブラウザは入れない。端末のための API は鍵を持つことを
/// 前提にしていて、ブラウザの承認が保証するものより多くのことができる。
pub struct LoggedIn(pub Session);

impl FromRequestParts<App> for LoggedIn {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &App) -> Result<Self, ApiError> {
        let Watcher { session, .. } = Watcher::from_request_parts(parts, state).await?;
        match session.is_browser {
            true => Err(StoreError::NotAllowed("only the app can do this").into()),
            false => Ok(Self(session)),
        }
    }
}

/// 承認された端末かブラウザ
pub struct Member {
    pub actor: Principal,
    pub session: Session,
}

impl FromRequestParts<App> for Member {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &App) -> Result<Self, ApiError> {
        let Watcher { session, .. } = Watcher::from_request_parts(parts, state).await?;
        Ok(Self {
            actor: approved(&session)?,
            session,
        })
    }
}

/// ログインの一覧を見て、切れるもの。端末は承認を待っていてもよい。ブラウザは承認されていること
pub struct AccountMember(pub Session);

impl FromRequestParts<App> for AccountMember {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &App) -> Result<Self, ApiError> {
        let Watcher { session, .. } = Watcher::from_request_parts(parts, state).await?;
        match session.is_browser && !session.is_approved {
            true => Err(StoreError::DeviceNotApproved.into()),
            false => Ok(Self(session)),
        }
    }
}

/// ログインしている端末かブラウザと、そのアクセストークンの残りの時間
pub struct Watcher {
    pub session: Session,
    pub lifetime: Duration,
}

impl FromRequestParts<App> for Watcher {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, App(app): &App) -> Result<Self, ApiError> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim())
            .ok_or_else(ApiError::unauthorized)?;
        let access = app.tokens.verify(token)?;
        let session = app
            .store
            .session(access.session)
            .await?
            .ok_or_else(ApiError::unauthorized)?;
        Ok(Self {
            session,
            lifetime: access.lifetime,
        })
    }
}

#[derive(Serialize)]
pub struct Methods {
    password: bool,
    passkey: bool,
    providers: Vec<String>,
}

pub async fn methods(State(App(app)): State<App>) -> Reply<Methods> {
    reply(Methods {
        password: app.login.has_passwords,
        passkey: app.passkeys.is_some(),
        providers: app
            .providers
            .all()
            .iter()
            .map(|provider| provider.name.clone())
            .collect(),
    })
}

pub async fn token(
    State(App(app)): State<App>,
    Body(request): Body<TokenRequest>,
) -> Reply<Tokens> {
    let IssuedTokens {
        session,
        refresh_token,
    } = match request {
        TokenRequest::AuthorizationCode {
            code,
            code_verifier,
        } => {
            app.store
                .redeem_authorization_code(&code, &code_verifier, Client::App)
                .await?
        }
        TokenRequest::RefreshToken { refresh_token } => app.store.refresh(&refresh_token).await?,
    };
    reply(Tokens {
        access_token: app.tokens.issue(&session),
        refresh_token,
        expires_in: token::LIFETIME,
        user_id: session.principal.map(|principal| principal.user.as_str()),
    })
}

pub async fn revoke(
    State(App(app)): State<App>,
    Body(request): Body<RevokeRequest>,
) -> Reply<Done> {
    app.store.revoke(&request.refresh_token).await?;
    reply(Done {})
}

pub async fn sessions(
    State(App(app)): State<App>,
    AccountMember(session): AccountMember,
) -> Reply<Logins> {
    let sessions = app.store.sessions(session.account).await?;
    reply(Logins {
        sessions: sessions
            .into_iter()
            .map(|other| Login {
                is_current: other.id == session.id,
                id: other.id,
                device_id: other.device_id,
                device_name: other.device_name,
                is_browser: other.is_browser,
                last_used_at: other.last_used_at,
            })
            .collect(),
    })
}

pub async fn end_session(
    State(App(app)): State<App>,
    AccountMember(session): AccountMember,
    Path(id): Path<Uuid>,
) -> Reply<Done> {
    app.store.end_session(session.account, id).await?;
    reply(Done {})
}
