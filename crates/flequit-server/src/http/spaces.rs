//! 置き場、アクセスの一覧、荷の送受信

use axum::extract::{Path, Query, State};
use flequit_infrastructure_automerge::signatures::SignedDocumentId;
use flequit_sync::api::{
    AccessLists, CreateSpace, CreatedSpace, Done, PushItems, PushResult, PushResults, PutAccess,
    ReceivedItem, ReceivedItems, SpaceSummary, SyncStatus, WireItem,
};
use flequit_sync::{AccessList, Item, SpaceId, SyncError};
use serde::Deserialize;
use uuid::Uuid;

use super::auth::Approved;
use super::error::ApiError;
use super::{App, Body, Reply, reply};
use crate::store::{PageLimit, PushOutcome, RejectReason, SpaceStatus, StoreError};

pub async fn status(State(App(app)): State<App>, Approved(actor): Approved) -> Reply<SyncStatus> {
    let spaces = app.store.status(&actor).await?;
    reply(SyncStatus {
        store_id: app.store.id(),
        spaces: spaces.into_iter().map(summary).collect(),
    })
}

fn summary(space: SpaceStatus) -> SpaceSummary {
    SpaceSummary {
        space_id: space.space,
        doc: space.doc.to_hex(),
        kind: space.kind,
        mode: space.mode,
        role: space.role.as_str().into(),
        last_seq: space.last_seq,
        access_seq: space.access_seq,
        record_seqs: space
            .record_seqs
            .into_iter()
            .map(|(key, seq)| (key.to_hex(), seq))
            .collect(),
        member_requests: space.member_requests,
    }
}

pub async fn create(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Body(request): Body<CreateSpace>,
) -> Reply<CreatedSpace> {
    let doc = SignedDocumentId::from_hex(&request.doc)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    reply(CreatedSpace {
        space_id: app.store.create_space(&actor, doc, request.kind).await?,
    })
}

pub async fn remove(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
) -> Reply<Done> {
    app.store.delete_space(&actor, SpaceId(id)).await?;
    reply(Done {})
}

#[derive(Deserialize)]
pub struct After {
    #[serde(default)]
    after: u64,
}

pub async fn items(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
    Query(After { after }): Query<After>,
) -> Reply<ReceivedItems> {
    let page = app
        .store
        .items_after(&actor, SpaceId(id), after, PageLimit::default())
        .await?;
    reply(ReceivedItems {
        items: page
            .items
            .iter()
            .map(|stored| ReceivedItem {
                seq: stored.seq,
                item: WireItem::new(&stored.item),
            })
            .collect(),
        has_more: page.has_more,
    })
}

pub async fn push(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
    Body(request): Body<PushItems>,
) -> Reply<PushResults> {
    let items = parse_items(&request)?;
    let outcomes = app.store.push_items(&actor, SpaceId(id), &items).await?;
    reply(PushResults {
        results: outcomes
            .into_iter()
            .map(|outcome| match outcome {
                PushOutcome::Stored(seq) | PushOutcome::AlreadyStored(seq) => {
                    PushResult::Stored(seq)
                }
                PushOutcome::Rejected(reason) => PushResult::Rejected(name(&reason).into()),
            })
            .collect(),
    })
}

fn parse_items(request: &PushItems) -> Result<Vec<Item>, ApiError> {
    request
        .items
        .iter()
        .map(WireItem::parse)
        .collect::<Result<_, SyncError>>()
        .map_err(|e| ApiError::bad_request(e.to_string()))
}

/// 退出する。退出の変更までの荷を一緒に送る
pub async fn leave(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
    Body(request): Body<PushItems>,
) -> Reply<Done> {
    let items = parse_items(&request)?;
    app.store.leave_space(&actor, SpaceId(id), &items).await?;
    reply(Done {})
}

fn name(reason: &RejectReason) -> &'static str {
    match reason {
        RejectReason::OutOfOrder => "out_of_order",
        RejectReason::Conflict => "conflict",
        RejectReason::UnknownKey => "unknown_key",
        RejectReason::BadSignature => "bad_signature",
        RejectReason::NotAWriter => "not_a_writer",
        RejectReason::WrongMode => "wrong_mode",
        RejectReason::Malformed(_) => "malformed",
    }
}

#[derive(Deserialize)]
pub struct From {
    #[serde(default)]
    from: u64,
}

pub async fn access_lists(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
    Query(From { from }): Query<From>,
) -> Reply<AccessLists> {
    let lists = app.store.access_lists(&actor, SpaceId(id), from).await?;
    reply(AccessLists {
        lists: lists
            .iter()
            .map(|list| serde_json::from_str(&list.to_json()))
            .collect::<Result<_, _>>()
            .map_err(|e| StoreError::Corrupt(e.to_string()))?,
    })
}

pub async fn put_access(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
    Body(request): Body<PutAccess>,
) -> Reply<Done> {
    let list = AccessList::from_json(&request.list.to_string())
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if list.access.space != SpaceId(id) {
        return Err(ApiError::bad_request(
            "the access list is for another space",
        ));
    }
    app.store.put_access(&actor, &list).await?;
    reply(Done {})
}
