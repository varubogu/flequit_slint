//! 置き場、アクセスの一覧、荷の送受信

use axum::extract::{Path, Query, State};
use flequit_infrastructure_automerge::signatures::SignedDocumentId;
use flequit_sync::api::{
    AccessLists, AddKeyWraps, CreateSpace, CreatedSpace, Done, ModeChange, ModeChangeStep,
    PreparedChange, PushItems, PushResult, PushResults, PutAccess, ReceivedItem, ReceivedItems,
    SpaceKeys, SpaceSummary, SyncStatus, WireItem, WireKeyWrap, WirePreviousKey,
};
use flequit_sync::{AccessList, Item, KeyWrap, SpaceId, SyncError};
use serde::Deserialize;
use uuid::Uuid;

use super::auth::Approved;
use super::error::ApiError;
use super::{App, Body, Reply, reply};
use crate::store::{NewKeys, PageLimit, PushOutcome, RejectReason, SpaceStatus, StoreError};

pub async fn status(State(App(app)): State<App>, Approved(actor): Approved) -> Reply<SyncStatus> {
    let content = app.store.content().await?;
    let spaces = app.store.status(&actor).await?;
    reply(SyncStatus {
        store_id: app.store.id(),
        content: content.content,
        target: content.target,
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
        are_keys_due: space.are_keys_due,
        change: space.change,
    }
}

pub async fn create(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Body(request): Body<CreateSpace>,
) -> Reply<CreatedSpace> {
    let doc = SignedDocumentId::from_hex(&request.doc)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if request.mode != app.store.content().await?.content {
        return Err(StoreError::OtherMode.into());
    }
    reply(CreatedSpace {
        space_id: app
            .store
            .create_space(&actor, doc, request.kind, request.mode)
            .await?,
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
        RejectReason::OldKey => "old_key",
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
    let keys = request
        .keys
        .map(|keys| {
            Ok(NewKeys {
                previous: keys
                    .previous
                    .as_ref()
                    .map(WirePreviousKey::parse)
                    .transpose()?,
                wraps: parse_wraps(&keys.wraps)?,
            })
        })
        .transpose()
        .map_err(|e: SyncError| ApiError::bad_request(e.to_string()))?;
    app.store.put_access(&actor, &list, keys.as_ref()).await?;
    reply(Done {})
}

fn parse_wraps(wraps: &[WireKeyWrap]) -> Result<Vec<KeyWrap>, SyncError> {
    wraps.iter().map(WireKeyWrap::parse).collect()
}

pub async fn key_wraps(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
) -> Reply<SpaceKeys> {
    let keys = app.store.space_keys(&actor, SpaceId(id)).await?;
    reply(SpaceKeys {
        epoch: keys.epoch,
        previous: keys.previous.iter().map(WirePreviousKey::new).collect(),
        wraps: keys.wraps.iter().map(WireKeyWrap::new).collect(),
    })
}

pub async fn add_key_wraps(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
    Body(request): Body<AddKeyWraps>,
) -> Reply<Done> {
    let wraps = parse_wraps(&request.wraps).map_err(|e| ApiError::bad_request(e.to_string()))?;
    app.store
        .add_key_wraps(&actor, SpaceId(id), request.epoch, &wraps)
        .await?;
    reply(Done {})
}

pub async fn mode_change(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
) -> Reply<ModeChange> {
    let info = app.store.mode_change(&actor, SpaceId(id)).await?;
    reply(ModeChange {
        target: info.target,
        server_key: info.server_key.to_hex(),
        next_epoch: info.next_epoch,
        prepared: info.prepared.map(|(preparation, sample)| PreparedChange {
            list: preparation.list,
            keys: preparation.keys,
            sample: sample.map(|stored| ReceivedItem {
                seq: stored.seq,
                item: WireItem::new(&stored.item),
            }),
        }),
    })
}

pub async fn change_mode(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
    Body(request): Body<ModeChangeStep>,
) -> Reply<Done> {
    let space = SpaceId(id);
    match request {
        ModeChangeStep::Prepare(preparation) => {
            app.store
                .prepare_mode_change(&actor, space, &preparation)
                .await?;
        }
        ModeChangeStep::Confirm(report) => {
            let report = report
                .parse()
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            app.store
                .confirm_mode_change(&actor, space, &report)
                .await?;
        }
    }
    reply(Done {})
}
