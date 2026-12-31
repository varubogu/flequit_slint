//! ②の結び付け、鍵の一覧、端末の承認

use axum::extract::{Path, State};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyId, PublicKey};
use flequit_model::types::id_types::UserId;
use flequit_sync::api::{
    Added, AskForApproval, Challenge, DeviceRequest, DeviceRequests, Done, Keys, LinkRequest, Me,
};
use flequit_sync::{LinkProof, Principal};
use serde_json::Value;
use uuid::Uuid;

use super::auth::LoggedIn;
use super::error::ApiError;
use super::{App, Body, Reply, reply};
use crate::store::{Session, Store, StoreError};

pub async fn challenge(
    State(App(app)): State<App>,
    LoggedIn(session): LoggedIn,
) -> Reply<Challenge> {
    let nonce = app.store.link_nonce(&session).await?;
    reply(Challenge {
        nonce: hex::encode(nonce),
    })
}

async fn describe(store: &Store, session: &Session) -> Result<Me, StoreError> {
    Ok(Me {
        user_id: session.principal.map(|principal| principal.user.as_str()),
        root: session.principal.map(|principal| principal.root.to_hex()),
        is_approved: session.is_approved,
        email: store.name_of(session.account).await?,
    })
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
    reply(describe(&app.store, &session).await?)
}

pub async fn me(State(App(app)): State<App>, LoggedIn(session): LoggedIn) -> Reply<Me> {
    reply(describe(&app.store, &session).await?)
}

pub async fn keys(State(App(app)): State<App>, LoggedIn(session): LoggedIn) -> Reply<Keys> {
    let principal = session.principal.ok_or(StoreError::NotFound)?;
    let entries = app.store.key_entries(&principal).await?;
    reply(to_wire(&entries)?)
}

pub(super) fn to_wire(entries: &[KeyEntry]) -> Result<Keys, StoreError> {
    Ok(Keys {
        keys: entries.iter().map(entry_value).collect::<Result<_, _>>()?,
    })
}

fn entry_value(entry: &KeyEntry) -> Result<Value, StoreError> {
    serde_json::from_str(&entry.to_json()).map_err(|e| StoreError::Corrupt(e.to_string()))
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

pub async fn request_approval(
    State(App(app)): State<App>,
    LoggedIn(session): LoggedIn,
    Body(request): Body<AskForApproval>,
) -> Reply<Done> {
    let receive_key = KeyEntry::from_json(&request.receive_key.to_string())
        .map_err(|e| ApiError::bad_request(format!("receive_key: {e}")))?;
    app.store.request_approval(&session, &receive_key).await?;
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
            .map(|device| {
                Ok(DeviceRequest {
                    id: device.id,
                    public_key: hex::encode(device.public_key.as_bytes()),
                    receive_key: entry_value(&device.receive_key)?,
                    device_name: device.device_name,
                    created_at: device.created_at,
                })
            })
            .collect::<Result<_, StoreError>>()?,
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

pub(super) fn parse_entries(values: &[Value]) -> Result<Vec<KeyEntry>, ApiError> {
    values
        .iter()
        .map(|value| {
            KeyEntry::from_json(&value.to_string())
                .map_err(|e| ApiError::bad_request(format!("key entry: {e}")))
        })
        .collect()
}

pub fn fixed_hex(value: &str) -> Option<[u8; 32]> {
    hex::decode(value).ok()?.try_into().ok()
}
