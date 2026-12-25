//! ②の結び付け、鍵の一覧、端末の承認

use axum::extract::{Path, State};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyId, PublicKey};
use flequit_model::types::id_types::UserId;
use flequit_sync::{LinkProof, Principal};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::auth::LoggedIn;
use super::error::ApiError;
use super::{App, Body, Done, Reply, reply};
use crate::store::{Session, StoreError};

#[derive(Serialize)]
pub struct Challenge {
    /// 16 進
    nonce: String,
}

pub async fn challenge(
    State(App(app)): State<App>,
    LoggedIn(session): LoggedIn,
) -> Reply<Challenge> {
    let nonce = app.store.link_nonce(&session).await?;
    reply(Challenge {
        nonce: hex::encode(nonce),
    })
}

#[derive(Deserialize)]
pub struct LinkRequest {
    user_id: String,
    /// 指紋の起点（復旧鍵の鍵 ID）、16 進
    root: String,
    /// 端末鍵の公開鍵、16 進
    public_key: String,
    nonce: String,
    /// `flequit_sync::LinkProof` の署名、base64url
    sig: String,
    /// 端末が知っている鍵の一覧の項目
    #[serde(default)]
    keys: Vec<Value>,
}

/// 端末から見た、自分の結び付きの様子
#[derive(Serialize)]
pub struct Me {
    user_id: Option<String>,
    root: Option<String>,
    is_approved: bool,
}

impl From<&Session> for Me {
    fn from(session: &Session) -> Self {
        Self {
            user_id: session.principal.map(|principal| principal.user.as_str()),
            root: session.principal.map(|principal| principal.root.to_hex()),
            is_approved: session.is_approved,
        }
    }
}

pub async fn link(
    State(App(app)): State<App>,
    LoggedIn(session): LoggedIn,
    Body(request): Body<LinkRequest>,
) -> Reply<Me> {
    let malformed = |what: &str| ApiError::bad_request(format!("{what} is malformed"));
    let proof = LinkProof {
        principal: Principal {
            user: UserId::try_from_str(&request.user_id).map_err(|_| malformed("user_id"))?,
            root: KeyId::from_hex(&request.root).map_err(|_| malformed("root"))?,
        },
        public_key: fixed_hex(&request.public_key)
            .and_then(|key| PublicKey::from_bytes(&key).ok())
            .ok_or_else(|| malformed("public_key"))?,
        sig: URL_SAFE_NO_PAD
            .decode(&request.sig)
            .ok()
            .and_then(|sig| sig.try_into().ok())
            .ok_or_else(|| malformed("sig"))?,
    };
    let nonce = fixed_hex(&request.nonce).ok_or_else(|| malformed("nonce"))?;
    let entries = parse_entries(&request.keys)?;
    let session = app
        .store
        .link(&session, app.public_url.as_str(), &nonce, &proof, &entries)
        .await?;
    reply(Me::from(&session))
}

pub async fn me(LoggedIn(session): LoggedIn) -> Reply<Me> {
    reply(Me::from(&session))
}

#[derive(Serialize, Deserialize)]
pub struct Keys {
    keys: Vec<Value>,
}

pub async fn keys(State(App(app)): State<App>, LoggedIn(session): LoggedIn) -> Reply<Keys> {
    let principal = session.principal.ok_or(StoreError::NotFound)?;
    let entries = app.store.key_entries(&principal).await?;
    reply(Keys {
        keys: entries
            .iter()
            .map(|entry| serde_json::from_str(&entry.to_json()))
            .collect::<Result<_, _>>()
            .map_err(|e| StoreError::Corrupt(e.to_string()))?,
    })
}

#[derive(Serialize)]
pub struct Added {
    added: usize,
}

pub async fn add_keys(
    State(App(app)): State<App>,
    LoggedIn(session): LoggedIn,
    Body(request): Body<Keys>,
) -> Reply<Added> {
    let entries = parse_entries(&request.keys)?;
    reply(Added {
        added: app.store.add_own_key_entries(&session, &entries).await?,
    })
}

#[derive(Serialize)]
pub struct DeviceRequests {
    requests: Vec<DeviceRequest>,
}

#[derive(Serialize)]
struct DeviceRequest {
    id: Uuid,
    public_key: String,
    device_name: String,
    created_at: i64,
}

pub async fn request_approval(
    State(App(app)): State<App>,
    LoggedIn(session): LoggedIn,
) -> Reply<Done> {
    app.store.request_approval(&session).await?;
    reply(Done {})
}

pub async fn device_requests(
    State(App(app)): State<App>,
    LoggedIn(session): LoggedIn,
) -> Reply<DeviceRequests> {
    let pending = app.store.pending_devices(&session).await?;
    reply(DeviceRequests {
        requests: pending
            .into_iter()
            .map(|device| DeviceRequest {
                id: device.id,
                public_key: hex::encode(device.public_key.as_bytes()),
                device_name: device.device_name,
                created_at: device.created_at,
            })
            .collect(),
    })
}

pub async fn remove_device_request(
    State(App(app)): State<App>,
    LoggedIn(session): LoggedIn,
    Path(id): Path<Uuid>,
) -> Reply<Done> {
    app.store.remove_device_request(&session, id).await?;
    reply(Done {})
}

fn parse_entries(values: &[Value]) -> Result<Vec<KeyEntry>, ApiError> {
    values
        .iter()
        .map(|value| {
            KeyEntry::from_json(&value.to_string())
                .map_err(|e| ApiError::bad_request(format!("key entry: {e}")))
        })
        .collect()
}

fn fixed_hex(value: &str) -> Option<[u8; 32]> {
    hex::decode(value).ok()?.try_into().ok()
}
