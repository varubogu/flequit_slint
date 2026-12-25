//! 参加の依頼と、共有している相手の鍵の一覧

use axum::extract::{Path, State};
use flequit_infrastructure_automerge::signatures::KeyId;
use flequit_model::types::id_types::UserId;
use flequit_sync::api::{Added, AskToJoin, Done, Keys, MemberRequest, MemberRequests};
use flequit_sync::{Principal, SpaceId};
use uuid::Uuid;

use super::auth::Approved;
use super::error::ApiError;
use super::users::{parse_entries, to_wire};
use super::{App, Body, Reply, reply};

fn principal(user: Uuid, root: &str) -> Result<Principal, ApiError> {
    Ok(Principal {
        user: UserId(user),
        root: KeyId::from_hex(root).map_err(|_| ApiError::bad_request("root is malformed"))?,
    })
}

pub async fn keys(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path((user, root)): Path<(Uuid, String)>,
) -> Reply<Keys> {
    let person = principal(user, &root)?;
    let entries = app.store.key_entries_seen_by(&actor, &person).await?;
    reply(to_wire(&entries)?)
}

/// 本人でなくても届けられる。サーバに登録していないメンバーの変更を、所有者が載せるため
pub async fn add_keys(
    State(App(app)): State<App>,
    Approved(_): Approved,
    Path((user, root)): Path<(Uuid, String)>,
    Body(request): Body<Keys>,
) -> Reply<Added> {
    let person = principal(user, &root)?;
    let entries = parse_entries(&request.keys)?;
    reply(Added {
        added: app.store.add_key_entries(&person, &entries).await?,
    })
}

pub async fn ask_to_join(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
    Body(request): Body<AskToJoin>,
) -> Reply<Done> {
    app.store
        .request_membership(&actor, SpaceId(id), &request.display_name)
        .await?;
    reply(Done {})
}

pub async fn requests(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
) -> Reply<MemberRequests> {
    let requests = app.store.member_requests(&actor, SpaceId(id)).await?;
    reply(MemberRequests {
        requests: requests
            .into_iter()
            .map(|request| MemberRequest {
                user_id: request.principal.user.to_string(),
                root: request.principal.root.to_hex(),
                display_name: request.display_name,
                created_at: request.created_at,
            })
            .collect(),
    })
}

pub async fn remove_request(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path((id, user, root)): Path<(Uuid, Uuid, String)>,
) -> Reply<Done> {
    let requester = principal(user, &root)?;
    app.store
        .remove_member_request(&actor, SpaceId(id), &requester)
        .await?;
    reply(Done {})
}
