//! トークンとセッション

use axum::extract::{FromRequestParts, Path, State};
use axum::http::header;
use axum::http::request::Parts;
use flequit_sync::Principal;
use flequit_sync::api::{Done, RevokeRequest, TokenRequest, Tokens};
use serde::Serialize;
use uuid::Uuid;

use super::error::ApiError;
use super::{App, Body, Reply, reply, token};
use crate::store::{IssuedTokens, Session, StoreError};

/// ログインしていて、②の鍵の一覧で認められている端末。置き場を読み書きできるのはこれだけ
pub struct Approved(pub Principal);

impl FromRequestParts<App> for Approved {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &App) -> Result<Self, ApiError> {
        let LoggedIn(session) = LoggedIn::from_request_parts(parts, state).await?;
        match session.principal {
            Some(principal) if session.is_approved => Ok(Self(principal)),
            _ => Err(StoreError::DeviceNotApproved.into()),
        }
    }
}

/// ログインしている端末。アクセストークンが正しく、セッションが続いていることを要求ごとに確かめる
///
/// セッションも見るので、サインアウトは 15 分を待たずに効く。
pub struct LoggedIn(pub Session);

impl FromRequestParts<App> for LoggedIn {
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
        let id = app.tokens.verify(token)?;
        let session = app
            .store
            .session(id)
            .await?
            .ok_or_else(ApiError::unauthorized)?;
        Ok(Self(session))
    }
}

#[derive(Serialize)]
pub struct Methods {
    password: bool,
    providers: [&'static str; 0],
}

pub async fn methods() -> Reply<Methods> {
    reply(Methods {
        password: true,
        providers: [],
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
                .redeem_authorization_code(&code, &code_verifier)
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

#[derive(Serialize)]
pub struct Sessions {
    sessions: Vec<SessionInfo>,
}

#[derive(Serialize)]
struct SessionInfo {
    id: Uuid,
    device_id: Uuid,
    device_name: String,
    last_used_at: i64,
    is_current: bool,
}

pub async fn sessions(State(App(app)): State<App>, LoggedIn(session): LoggedIn) -> Reply<Sessions> {
    let sessions = app.store.sessions(session.account).await?;
    reply(Sessions {
        sessions: sessions
            .into_iter()
            .map(|other| SessionInfo {
                is_current: other.id == session.id,
                id: other.id,
                device_id: other.device_id,
                device_name: other.device_name,
                last_used_at: other.last_used_at,
            })
            .collect(),
    })
}

pub async fn end_session(
    State(App(app)): State<App>,
    LoggedIn(session): LoggedIn,
    Path(id): Path<Uuid>,
) -> Reply<Done> {
    app.store.end_session(session.account, id).await?;
    reply(Done {})
}
