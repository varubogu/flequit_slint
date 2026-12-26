//! 人（[`Principal`]）と、その鍵の一覧

use std::collections::HashSet;

use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyEntryOp, KeyId, KeyList, KeyRole};
use flequit_model::types::id_types::UserId;
use flequit_sync::Principal;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set, TransactionTrait,
};

use super::entities::{key_entry, principal, principal_key};
use super::notices::Topic;
use super::{Store, StoreError, fixed, now_ms, to_db};

impl Store {
    /// 鍵の一覧の項目を預かる。すでにある項目は数えない
    ///
    /// 項目はそれぞれ署名を持つので、持ち主でなくても届けられる（同期フォルダだけを使っているメンバーの一覧を
    /// 所有者が載せる等）。有効な鍵が承認していない項目が 1 つでもあれば、何も預からない。
    pub async fn add_key_entries(
        &self,
        principal: &Principal,
        entries: &[KeyEntry],
    ) -> Result<usize, StoreError> {
        let txn = self.db.begin().await?;
        let added = insert_key_entries(&txn, principal, entries).await?;
        self.commit(txn, (added > 0).then_some(Topic::Person(*principal)))
            .await?;
        Ok(added)
    }

    /// 預かっている鍵の一覧の項目。届いた順。知らない人なら空
    pub async fn key_entries(&self, principal: &Principal) -> Result<Vec<KeyEntry>, StoreError> {
        stored_entries(&self.db, principal).await
    }
}

/// [`Store::add_key_entries`] の本体。新しく預かった項目の数を返す
pub(super) async fn insert_key_entries(
    txn: &impl ConnectionTrait,
    principal: &Principal,
    entries: &[KeyEntry],
) -> Result<usize, StoreError> {
    principal::Entity::insert(principal::ActiveModel {
        user_id: Set(principal.user.0),
        root: Set(principal.root.0.to_vec()),
        created_at: Set(now_ms()),
    })
    .on_conflict_do_nothing_on([principal::Column::UserId, principal::Column::Root])
    .exec_without_returning(txn)
    .await?;
    lock_principal(txn, principal).await?;

    let stored = stored_entries(txn, principal).await?;
    let before = KeyList::evaluate(principal.user, principal.root, &stored);
    let mut known: HashSet<String> = stored.iter().map(KeyEntry::to_json).collect();
    let mut all = stored;
    let mut added = Vec::new();
    for entry in entries {
        let json = entry.to_json();
        if known.insert(json.clone()) {
            all.push(entry.clone());
            added.push((entry, json));
        }
    }
    let list = KeyList::evaluate(principal.user, principal.root, &all);
    if list.key(&principal.root).is_none() {
        return Err(StoreError::Invalid(
            "the key list does not start from its root".into(),
        ));
    }
    for (entry, _) in &added {
        // 一覧そのものは順序を持たず、失効した鍵の承認も有効と読む。サーバは届いた順を知っているので、
        // 失効させた端末が後から別の鍵を承認したり、ほかの端末を失効させたりするのを入口で止める
        if before
            .key(&entry.by)
            .is_some_and(|key| key.cutoff.is_some())
        {
            return Err(StoreError::Invalid(
                "a key entry is approved by a revoked key".into(),
            ));
        }
        if !is_in_effect(&list, entry) {
            return Err(StoreError::Invalid(
                "a key entry is not approved by a valid key".into(),
            ));
        }
    }

    let first = all.len() - added.len();
    for (index, (entry, json)) in added.iter().enumerate() {
        key_entry::Entity::insert(key_entry::ActiveModel {
            user_id: Set(principal.user.0),
            root: Set(principal.root.0.to_vec()),
            position: Set(to_db((first + index) as u64)?),
            entry: Set(json.clone()),
        })
        .exec_without_returning(txn)
        .await?;
        if let KeyEntryOp::Add { public_key, .. } = &entry.op {
            principal_key::Entity::insert(principal_key::ActiveModel {
                key_id: Set(public_key.key_id().0.to_vec()),
                user_id: Set(principal.user.0),
                root: Set(principal.root.0.to_vec()),
            })
            .on_conflict_do_nothing_on([
                principal_key::Column::KeyId,
                principal_key::Column::UserId,
                principal_key::Column::Root,
            ])
            .exec_without_returning(txn)
            .await?;
        }
    }
    Ok(added.len())
}

/// 項目が `list` の中で効いているか: 同じ人のもので、有効な鍵が承認していて、起点を騙っていない
fn is_in_effect(list: &KeyList, entry: &KeyEntry) -> bool {
    let approved = list
        .key(&entry.by)
        .is_some_and(|approver| entry.user == list.user && entry.verify(&approver.public_key));
    let target = match &entry.op {
        KeyEntryOp::Add { public_key, role } => list
            .key(&public_key.key_id())
            .is_some_and(|key| key.role == *role),
        KeyEntryOp::Revoke { key, .. } => *key != list.root && list.key(key).is_some(),
        KeyEntryOp::Receive { .. } => list
            .key(&entry.by)
            .is_some_and(|key| key.role != KeyRole::Server),
    };
    approved && target
}

/// この人についての書き込みを、トランザクションが終わるまで独り占めする（`lock_space` と同じやり方）。
/// 鍵の一覧を預かっていない人なら `false`
pub(super) async fn lock_principal(
    txn: &impl ConnectionTrait,
    principal: &Principal,
) -> Result<bool, StoreError> {
    let locked = principal::Entity::update_many()
        .col_expr(
            principal::Column::CreatedAt,
            Expr::col(principal::Column::CreatedAt),
        )
        .filter(principal::Column::UserId.eq(principal.user.0))
        .filter(principal::Column::Root.eq(principal.root.0.to_vec()))
        .exec(txn)
        .await?;
    Ok(locked.rows_affected > 0)
}

async fn stored_entries(
    db: &impl ConnectionTrait,
    principal: &Principal,
) -> Result<Vec<KeyEntry>, StoreError> {
    key_entry::Entity::find()
        .filter(key_entry::Column::UserId.eq(principal.user.0))
        .filter(key_entry::Column::Root.eq(principal.root.0.to_vec()))
        .order_by_asc(key_entry::Column::Position)
        .all(db)
        .await?
        .iter()
        .map(|row| KeyEntry::from_json(&row.entry).map_err(|e| StoreError::Corrupt(e.to_string())))
        .collect()
}

pub(super) async fn key_list(
    db: &impl ConnectionTrait,
    principal: &Principal,
) -> Result<KeyList, StoreError> {
    let entries = stored_entries(db, principal).await?;
    Ok(KeyList::evaluate(principal.user, principal.root, &entries))
}

/// `key` を一覧に入れている人すべて
pub(super) async fn holders_of(
    db: &impl ConnectionTrait,
    key: &KeyId,
) -> Result<Vec<Principal>, StoreError> {
    principal_key::Entity::find()
        .filter(principal_key::Column::KeyId.eq(key.0.to_vec()))
        .all(db)
        .await?
        .iter()
        .map(|row| {
            Ok(Principal {
                user: UserId(row.user_id),
                root: KeyId(fixed(&row.root)?),
            })
        })
        .collect()
}
