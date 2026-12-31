//! `sealed` の置き場の鍵: 今の世代の鍵の包みと、前の世代の鍵
//!
//! どれも封をしたまま預かるだけで、サーバは開けられない。

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};

use flequit_infrastructure_automerge::signatures::{KeyId, ReceiveKey};
use flequit_model::types::id_types::UserId;
use flequit_model::types::project_types::MemberRole;
use flequit_sync::{ContentMode, KeyEpoch, KeyWrap, PreviousKey, Principal, SpaceId};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use sea_orm::{DatabaseConnection, TransactionTrait};

use super::entities::{key_wrap, previous_key, space, space_member};
use super::notices::Topic;
use super::principals::key_list;
use super::spaces::{current_access, role_in};
use super::{Store, StoreError, fixed, lock_space};

/// 包み 1 つと、封じた鍵 1 つの大きさの上限。今の形は 80 バイトと 60 バイト
const SIZE_LIMIT: usize = 512;

/// アクセスの一覧と一緒に届く、新しい世代の鍵
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct NewKeys {
    /// 1 つ前の世代の鍵。最初の世代には無い
    pub previous: Option<PreviousKey>,
    pub wraps: Vec<KeyWrap>,
}

/// 預かっている、置き場の鍵
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SpaceKeys {
    pub epoch: u32,
    /// 古い順
    pub previous: Vec<PreviousKey>,
    /// 今の世代の鍵の包み
    pub wraps: Vec<KeyWrap>,
}

impl Store {
    /// 置き場の鍵。読める人になら、ほかの人あての包みも見せる（開けられるのは宛先の端末だけ）
    pub async fn space_keys(
        &self,
        actor: &Principal,
        space: SpaceId,
    ) -> Result<SpaceKeys, StoreError> {
        // 世代と包みが食い違わないよう、更新の途中を見ない
        let txn = self.db.begin().await?;
        let row = lock_space(&txn, space).await?;
        role_in(&txn, space, actor)
            .await?
            .ok_or(StoreError::NotFound)?;
        let epoch = current_epoch(&txn, &row).await?;
        let previous = previous_keys(&txn, space).await?;
        Ok(SpaceKeys {
            epoch: epoch.epoch,
            previous,
            wraps: stored_wraps(&txn, space).await?,
        })
    }

    /// 今の世代の鍵の包みを足す。所有者は読める人すべてあてに、ほかの人は自分の端末あてに渡せる
    pub async fn add_key_wraps(
        &self,
        actor: &Principal,
        space: SpaceId,
        epoch: u32,
        wraps: &[KeyWrap],
    ) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        let row = lock_space(&txn, space).await?;
        let role = role_in(&txn, space, actor)
            .await?
            .ok_or(StoreError::NotFound)?;
        if current_epoch(&txn, &row).await?.epoch != epoch {
            return Err(StoreError::OldKey);
        }
        let mut known = HashMap::new();
        let recipients = recipients(&txn, space, role, actor, &mut known).await?;
        insert_wraps(&txn, space, wraps, &recipients).await?;
        self.commit(txn, [Topic::Space(space)]).await?;
        Ok(())
    }
}

async fn current_epoch(
    db: &impl ConnectionTrait,
    row: &space::Model,
) -> Result<KeyEpoch, StoreError> {
    current_access(db, row)
        .await?
        .and_then(|list| list.access.key_epoch)
        .ok_or_else(|| StoreError::Invalid("the space is not sealed".into()))
}

/// 新しい世代の鍵で置き換える。`txn` では、読める人がすでに新しい一覧のものになっている
pub(super) async fn replace_keys(
    txn: &impl ConnectionTrait,
    space: SpaceId,
    owner: &Principal,
    keys: &NewKeys,
) -> Result<(), StoreError> {
    if keys.wraps.is_empty() {
        return Err(StoreError::Invalid(
            "a new key comes with a wrap for each device".into(),
        ));
    }
    key_wrap::Entity::delete_many()
        .filter(key_wrap::Column::SpaceId.eq(space.0))
        .exec(txn)
        .await?;
    let mut known = HashMap::new();
    let recipients = recipients(txn, space, MemberRole::Owner, owner, &mut known).await?;
    insert_wraps(txn, space, &keys.wraps, &recipients).await?;
    if let Some(previous) = &keys.previous {
        check_size(&previous.sealed)?;
        previous_key::Entity::insert(previous_key::ActiveModel {
            space_id: Set(space.0),
            epoch: Set(previous.epoch.into()),
            sealed: Set(previous.sealed.clone()),
        })
        .exec_without_returning(txn)
        .await?;
    }
    Ok(())
}

/// 鍵を配り直す必要があるか（`api.rs` の `are_keys_due`）
pub(super) async fn are_keys_due(
    db: &DatabaseConnection,
    row: &space::Model,
    role: MemberRole,
    actor: &Principal,
    known: &mut HashMap<Principal, BTreeSet<ReceiveKey>>,
) -> Result<bool, StoreError> {
    if row.mode != ContentMode::Sealed.as_str() {
        return Ok(false);
    }
    let space = SpaceId(row.id);
    let wrapped: BTreeSet<ReceiveKey> = stored_wraps(db, space)
        .await?
        .into_iter()
        .map(|wrap| wrap.recipient)
        .collect();
    let recipients = recipients(db, space, role, actor, known).await?;
    Ok(match role {
        MemberRole::Owner => wrapped != recipients,
        _ => !recipients.is_subset(&wrapped),
    })
}

/// `actor` が包みを渡せる受け取り鍵。`known` は同じ人を何度も調べないための控え
pub(super) async fn recipients(
    db: &impl ConnectionTrait,
    space: SpaceId,
    role: MemberRole,
    actor: &Principal,
    known: &mut HashMap<Principal, BTreeSet<ReceiveKey>>,
) -> Result<BTreeSet<ReceiveKey>, StoreError> {
    let people = match role {
        MemberRole::Owner => space_member::Entity::find()
            .filter(space_member::Column::SpaceId.eq(space.0))
            .filter(space_member::Column::HasLeft.eq(false))
            .all(db)
            .await?
            .iter()
            .map(|row| {
                Ok(Principal {
                    user: UserId(row.user_id),
                    root: KeyId(fixed(&row.root)?),
                })
            })
            .collect::<Result<_, StoreError>>()?,
        _ => vec![*actor],
    };
    let mut keys = BTreeSet::new();
    for person in people {
        keys.extend(match known.entry(person) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let list = key_list(db, &person).await?;
                entry.insert(list.receive_keys().collect())
            }
        } as &BTreeSet<_>);
    }
    Ok(keys)
}

pub(super) async fn previous_keys(
    db: &impl ConnectionTrait,
    space: SpaceId,
) -> Result<Vec<PreviousKey>, StoreError> {
    previous_key::Entity::find()
        .filter(previous_key::Column::SpaceId.eq(space.0))
        .order_by_asc(previous_key::Column::Epoch)
        .all(db)
        .await?
        .into_iter()
        .map(|row| {
            Ok(PreviousKey {
                epoch: u32::try_from(row.epoch)
                    .map_err(|_| StoreError::Corrupt("a key epoch is out of range".into()))?,
                sealed: row.sealed,
            })
        })
        .collect()
}

/// 置き場の鍵をすべて消す
pub(super) async fn delete_keys(
    txn: &impl ConnectionTrait,
    space: SpaceId,
) -> Result<(), StoreError> {
    key_wrap::Entity::delete_many()
        .filter(key_wrap::Column::SpaceId.eq(space.0))
        .exec(txn)
        .await?;
    previous_key::Entity::delete_many()
        .filter(previous_key::Column::SpaceId.eq(space.0))
        .exec(txn)
        .await?;
    Ok(())
}

async fn stored_wraps(
    db: &impl ConnectionTrait,
    space: SpaceId,
) -> Result<Vec<KeyWrap>, StoreError> {
    key_wrap::Entity::find()
        .filter(key_wrap::Column::SpaceId.eq(space.0))
        .order_by_asc(key_wrap::Column::Recipient)
        .all(db)
        .await?
        .into_iter()
        .map(|row| {
            Ok(KeyWrap {
                recipient: ReceiveKey(fixed(&row.recipient)?),
                wrap: row.wrap,
            })
        })
        .collect()
}

pub(super) async fn insert_wraps(
    txn: &impl ConnectionTrait,
    space: SpaceId,
    wraps: &[KeyWrap],
    recipients: &BTreeSet<ReceiveKey>,
) -> Result<(), StoreError> {
    for wrap in wraps {
        if !recipients.contains(&wrap.recipient) {
            return Err(StoreError::Invalid(
                "a key wrap is for a device that may not read the space".into(),
            ));
        }
        check_size(&wrap.wrap)?;
        key_wrap::Entity::insert(key_wrap::ActiveModel {
            space_id: Set(space.0),
            recipient: Set(wrap.recipient.0.to_vec()),
            wrap: Set(wrap.wrap.clone()),
        })
        .on_conflict(
            OnConflict::columns([key_wrap::Column::SpaceId, key_wrap::Column::Recipient])
                .update_column(key_wrap::Column::Wrap)
                .to_owned(),
        )
        .exec_without_returning(txn)
        .await?;
    }
    Ok(())
}

pub(super) fn check_size(bytes: &[u8]) -> Result<(), StoreError> {
    if bytes.len() > SIZE_LIMIT {
        return Err(StoreError::Invalid("a sealed key is too large".into()));
    }
    Ok(())
}
