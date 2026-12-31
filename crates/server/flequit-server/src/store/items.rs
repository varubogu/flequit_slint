//! 荷の受け付けと受け渡し

use std::collections::HashMap;

use automerge::Change;
use flequit_infrastructure_automerge::signatures::{
    ChangeHash, KeyId, KeyList, RecordKind, SecretKey, SignatureRecord, SignedDocumentId,
};
use flequit_model::types::project_types::MemberRole;
use flequit_sync::{ContentMode, Item, ItemBody, Principal, SpaceId};
use sea_orm::{
    ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
    TransactionTrait,
};

use super::content::parse_mode;
use super::entities::{item, item_body, space, space_member};
use super::notices::Topic;
use super::principals::{holders_of, key_list};
use super::spaces::{current_access, role_in};
use super::usage::room_for;
use super::{StorageKey, Store, StoreError, cipher, fixed, from_db, lock_space, now_ms, to_db};

/// 送られた荷 1 つの結果
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PushOutcome {
    /// 預かった。通し番号
    Stored(u64),
    /// 前に預かった同じ荷。そのときの通し番号
    AlreadyStored(u64),
    Rejected(RejectReason),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RejectReason {
    /// 記録の連番が、預かっている最後のものに続かない
    OutOfOrder,
    /// 同じ連番に、違う記録を預かっている
    Conflict,
    /// 記録の鍵を知らない。先に鍵の一覧を届ける
    UnknownKey,
    /// 署名が正しくないか、鍵が失効している
    BadSignature,
    /// 署名した人が、今は書ける役割でない
    NotAWriter,
    /// 本体の方式が置き場と違う
    WrongMode,
    /// 本体を封じた鍵が、今の世代のものでない
    OldKey,
    /// 置き場の持ち主が、保存量の上限に達している
    OverLimit,
    /// 記録と本体が合わない、別の文書の記録など
    Malformed(String),
}

/// 預かっている荷と、置き場の中での通し番号（1 から）
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StoredItem {
    pub seq: u64,
    pub item: Item,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ItemPage {
    pub items: Vec<StoredItem>,
    /// この後にまだ荷がある
    pub has_more: bool,
}

/// 1 度に受け取る量の上限。荷 1 つだけで `bytes` を超えるときは、その 1 つを返す
#[derive(Clone, Copy, Debug)]
pub struct PageLimit {
    pub items: usize,
    pub bytes: usize,
}

impl Default for PageLimit {
    fn default() -> Self {
        Self {
            items: 500,
            bytes: 8 * 1024 * 1024,
        }
    }
}

/// 1 度にデータベースから読む荷の数
const READ_CHUNK: usize = 32;

impl Store {
    /// 荷を届いた順に確かめて預かる。拒んだ荷があっても、ほかの荷は預かる
    ///
    /// 確かめるのは、送った人が読めること、記録の署名と鍵、署名した人が書ける役割であること、
    /// 鍵ごとの連番が続くこと。変更の中身を取り込んでよいかは、受け取る端末が決める。
    /// 所有者が送る荷では、署名した人の今の役割を問わない（以前のメンバーの記録を含む履歴を載せるため）。
    pub async fn push_items(
        &self,
        actor: &Principal,
        space: SpaceId,
        items: &[Item],
    ) -> Result<Vec<PushOutcome>, StoreError> {
        let txn = self.db.begin().await?;
        let mut intake = self.open_intake(&txn, space, actor).await?;
        let mut outcomes = Vec::with_capacity(items.len());
        for item in items {
            outcomes.push(match intake.already_stored(item).await? {
                Some(outcome) => outcome,
                None => match intake.check(item).await? {
                    Some(reason) => PushOutcome::Rejected(reason),
                    None => PushOutcome::Stored(intake.store(item).await?),
                },
            });
        }
        intake.finish().await?;
        let has_new = outcomes
            .iter()
            .any(|outcome| matches!(outcome, PushOutcome::Stored(_)));
        self.commit(txn, has_new.then_some(Topic::Space(space)))
            .await?;
        Ok(outcomes)
    }

    /// 退出する。`items` は、自分の鍵で署名した退出の変更まで
    ///
    /// 役割によらず受け付け、以後は読み書きを止める。1 つでも預かれなければ退出もしない。
    pub async fn leave_space(
        &self,
        actor: &Principal,
        space: SpaceId,
        items: &[Item],
    ) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        let mut intake = self.open_intake(&txn, space, actor).await?;
        intake.start_leaving()?;
        let refuse = |reason: &RejectReason| match reason {
            RejectReason::OldKey => StoreError::OldKey,
            RejectReason::WrongMode => StoreError::OtherMode,
            RejectReason::OverLimit => StoreError::OverLimit,
            reason => StoreError::Invalid(format!("item: {reason:?}")),
        };
        let own = intake.key_list(actor).await?;
        if items.is_empty() || items.iter().any(|item| own.key(&item.record.key).is_none()) {
            return Err(StoreError::Invalid(
                "leaving takes the change that says so, signed by the member".into(),
            ));
        }
        for item in items {
            match intake.already_stored(item).await? {
                Some(PushOutcome::Rejected(reason)) => return Err(refuse(&reason)),
                Some(_) => {}
                None => match intake.check(item).await? {
                    Some(reason) => return Err(refuse(&reason)),
                    None => {
                        intake.store(item).await?;
                    }
                },
            }
        }
        intake.finish().await?;
        note_left(&txn, space, actor).await?;
        self.commit(txn, [Topic::Space(space), Topic::Person(*actor)])
            .await?;
        Ok(())
    }

    /// 通し番号 `after` より後の荷。番号の順
    pub async fn items_after(
        &self,
        actor: &Principal,
        space: SpaceId,
        after: u64,
        limit: PageLimit,
    ) -> Result<ItemPage, StoreError> {
        role_in(&self.db, space, actor)
            .await?
            .ok_or(StoreError::NotFound)?;
        let row = space::Entity::find_by_id(space.0)
            .one(&self.db)
            .await?
            .ok_or(StoreError::NotFound)?;
        self.read_items(space, parse_mode(&row.mode)?, after, limit)
            .await
    }

    /// 本体が `mode` の方式の荷。だれが読むのかは、呼び出す側が確かめておく
    pub(super) async fn read_items(
        &self,
        space: SpaceId,
        mode: ContentMode,
        after: u64,
        limit: PageLimit,
    ) -> Result<ItemPage, StoreError> {
        let mut items: Vec<StoredItem> = Vec::new();
        let mut size = 0;
        let mut after = to_db(after)?;
        loop {
            let rows = item::Entity::find()
                .filter(item::Column::SpaceId.eq(space.0))
                .filter(item::Column::Seq.gt(after))
                .order_by_asc(item::Column::Seq)
                .limit(READ_CHUNK as u64)
                .all(&self.db)
                .await?;
            let is_last = rows.len() < READ_CHUNK;
            for row_item in rows {
                if items.len() >= limit.items.max(1) {
                    return Ok(ItemPage {
                        items,
                        has_more: true,
                    });
                }
                let body = item_body::Entity::find_by_id((
                    space.0,
                    row_item.seq,
                    mode.as_str().to_string(),
                ))
                .one(&self.db)
                .await?
                .ok_or_else(|| StoreError::Corrupt("an item has no body".into()))?;
                size += row_item.record.len() + body.body.len();
                if !items.is_empty() && size > limit.bytes {
                    return Ok(ItemPage {
                        items,
                        has_more: true,
                    });
                }
                after = row_item.seq;
                items.push(self.restore(space, &row_item, body)?);
            }
            if is_last {
                return Ok(ItemPage {
                    items,
                    has_more: false,
                });
            }
        }
    }

    /// 置き場をロックし、荷を入れられるようにする
    pub(super) async fn open_intake<'a>(
        &'a self,
        txn: &'a DatabaseTransaction,
        space: SpaceId,
        actor: &Principal,
    ) -> Result<Intake<'a>, StoreError> {
        Intake::open(txn, &self.key, self.storage_limit, space, actor).await
    }

    pub(super) fn restore(
        &self,
        space: SpaceId,
        row: &item::Model,
        body: item_body::Model,
    ) -> Result<StoredItem, StoreError> {
        let record = SignatureRecord::from_json_line(&row.record)
            .map_err(|e| StoreError::Corrupt(e.to_string()))?;
        let body = match ContentMode::parse(&body.mode) {
            Some(ContentMode::Readable) => ItemBody::Readable(
                self.key
                    .decrypt(&body_context(space, &record), &body.body)?,
            ),
            Some(ContentMode::Sealed) => ItemBody::Sealed {
                epoch: body
                    .epoch
                    .and_then(|epoch| u32::try_from(epoch).ok())
                    .ok_or_else(|| StoreError::Corrupt("a sealed body has no epoch".into()))?,
                bytes: body.body,
            },
            None => return Err(StoreError::Corrupt("unknown content mode".into())),
        };
        Ok(StoredItem {
            seq: from_db(row.seq)?,
            item: Item { record, body },
        })
    }
}

/// `actor` に、置き場の読み書きを止める
pub(super) async fn note_left(
    txn: &DatabaseTransaction,
    space: SpaceId,
    actor: &Principal,
) -> Result<(), StoreError> {
    space_member::Entity::update_many()
        .col_expr(space_member::Column::HasLeft, true.into())
        .filter(space_member::Column::SpaceId.eq(space.0))
        .filter(space_member::Column::UserId.eq(actor.user.0))
        .filter(space_member::Column::Root.eq(actor.root.0.to_vec()))
        .exec(txn)
        .await?;
    Ok(())
}

/// 暗号化した本体を結び付ける相手: 置き場と記録。行を入れ替えると復号できない
fn body_context(space: SpaceId, record: &SignatureRecord) -> Vec<u8> {
    let mut context = b"flequit/item-body/v1\0".to_vec();
    context.extend_from_slice(space.0.as_bytes());
    context.extend_from_slice(&record.record_hash());
    context
}

/// 荷の本体の、保存する形
pub(super) fn new_body(
    key: &StorageKey,
    space: SpaceId,
    seq: i64,
    item: &Item,
) -> Result<item_body::ActiveModel, StoreError> {
    let (epoch, body) = match &item.body {
        ItemBody::Readable(bytes) => (
            None,
            key.encrypt(&body_context(space, &item.record), bytes)?,
        ),
        ItemBody::Sealed { epoch, bytes } => (Some(i64::from(*epoch)), bytes.clone()),
    };
    Ok(item_body::ActiveModel {
        space_id: Set(space.0),
        seq: Set(seq),
        mode: Set(item.body.mode().as_str().into()),
        epoch: Set(epoch),
        body: Set(body),
    })
}

/// 荷を保存するのに使うバイト数。記録と、保存する形の本体
fn size_of(item: &Item) -> i64 {
    let body = match &item.body {
        ItemBody::Readable(bytes) => bytes.len() + cipher::OVERHEAD,
        ItemBody::Sealed { bytes, .. } => bytes.len(),
    };
    i64::try_from(item.record.to_json_line().len() + body).unwrap_or(i64::MAX)
}

/// サーバが代わりに署名するもの
pub(super) enum Signed<'a> {
    Change(&'a Change),
    /// 所有者が引き受ける、もう預かっている履歴の先頭
    History(&'a [ChangeHash]),
}

/// 1 つの置き場へ荷を入れている間の状態。置き場は [`Store::open_intake`] から確定までロックされている
pub(super) struct Intake<'a> {
    txn: &'a DatabaseTransaction,
    storage_key: &'a StorageKey,
    space: SpaceId,
    row: space::Model,
    role: MemberRole,
    is_leaving: bool,
    /// 置き場の持ち主が、あと何バイト預けられるか。限りが無ければ `None`
    room: Option<i64>,
    /// 今の世代。封をしない置き場では `None`
    epoch: Option<u32>,
    /// 鍵ごとの、最後に預かった記録
    last_records: HashMap<KeyId, Option<SignatureRecord>>,
    key_lists: HashMap<Principal, KeyList>,
}

impl<'a> Intake<'a> {
    async fn open(
        txn: &'a DatabaseTransaction,
        storage_key: &'a StorageKey,
        limit: Option<u64>,
        space: SpaceId,
        actor: &Principal,
    ) -> Result<Self, StoreError> {
        let row = lock_space(txn, space).await?;
        let role = role_in(txn, space, actor)
            .await?
            .ok_or(StoreError::NotFound)?;
        let epoch = current_access(txn, &row)
            .await?
            .and_then(|list| list.access.key_epoch)
            .map(|key| key.epoch);
        let room = match limit {
            Some(limit) => room_for(txn, &row, limit).await?,
            None => None,
        };
        Ok(Self {
            txn,
            storage_key,
            space,
            row,
            role,
            is_leaving: false,
            room,
            epoch,
            last_records: HashMap::new(),
            key_lists: HashMap::new(),
        })
    }

    /// 以後の荷を、退出するためのものとして役割によらず預かる。所有者は退出できない
    pub(super) fn start_leaving(&mut self) -> Result<(), StoreError> {
        if self.role == MemberRole::Owner {
            return Err(StoreError::NotAllowed(
                "the owner hands the space over before leaving",
            ));
        }
        self.is_leaving = true;
        self.ignore_limit();
        Ok(())
    }

    /// 以後の荷を、上限によらず預かる
    pub(super) fn ignore_limit(&mut self) {
        self.room = None;
    }

    /// 同じ鍵・同じ連番の記録をすでに預かっていれば、その結果
    async fn already_stored(&self, item: &Item) -> Result<Option<PushOutcome>, StoreError> {
        let Ok(record_seq) = i64::try_from(item.record.seq) else {
            return Ok(None);
        };
        let stored = item::Entity::find()
            .filter(item::Column::SpaceId.eq(self.space.0))
            .filter(item::Column::KeyId.eq(item.record.key.0.to_vec()))
            .filter(item::Column::RecordSeq.eq(record_seq))
            .one(self.txn)
            .await?;
        Ok(match stored {
            None => None,
            Some(row) if row.record == item.record.to_json_line() => {
                Some(PushOutcome::AlreadyStored(from_db(row.seq)?))
            }
            Some(_) => Some(PushOutcome::Rejected(RejectReason::Conflict)),
        })
    }

    /// 預かれない理由。`None` なら預かってよい
    async fn check(&mut self, item: &Item) -> Result<Option<RejectReason>, StoreError> {
        let record = &item.record;
        if item.body.mode().as_str() != self.row.mode {
            return Ok(Some(RejectReason::WrongMode));
        }
        if let ItemBody::Sealed { epoch, .. } = &item.body
            && Some(*epoch) != self.epoch
        {
            return Ok(Some(RejectReason::OldKey));
        }
        if record.doc.0 != fixed::<16>(&self.row.doc)? {
            return Ok(Some(RejectReason::Malformed(
                "the record is for another document".into(),
            )));
        }
        let follows = match self.last_record(&record.key).await? {
            None => record.seq == 0 && record.prev.is_none(),
            Some(last) => {
                last.seq.checked_add(1) == Some(record.seq)
                    && record.prev == Some(last.record_hash())
            }
        };
        if !follows {
            return Ok(Some(RejectReason::OutOfOrder));
        }
        if let Some(reason) = self.check_signer(record).await? {
            return Ok(Some(reason));
        }
        if item.body.mode() == ContentMode::Readable
            && let Err(error) = item.check_readable()
        {
            return Ok(Some(RejectReason::Malformed(error.to_string())));
        }
        if self.room.is_some_and(|room| room < size_of(item)) {
            // 1 つ入らなかったら、続く小さな荷も入れない
            self.room = Some(0);
            return Ok(Some(RejectReason::OverLimit));
        }
        Ok(None)
    }

    /// 署名した人として通る人が 1 人でもいればよい（同じ公開鍵を複数の人が一覧に入れることがある）
    async fn check_signer(
        &mut self,
        record: &SignatureRecord,
    ) -> Result<Option<RejectReason>, StoreError> {
        let holders = holders_of(self.txn, &record.key).await?;
        if holders.is_empty() {
            return Ok(Some(RejectReason::UnknownKey));
        }
        let mut reason = RejectReason::BadSignature;
        for holder in holders {
            let list = self.key_list(&holder).await?;
            let signed = list
                .key(&record.key)
                .is_some_and(|key| record.verify(&key.public_key))
                && list.allows(&record.key, record.doc, record.seq);
            if !signed {
                continue;
            }
            let may_write = self.role == MemberRole::Owner
                || self.is_leaving
                || role_in(self.txn, self.space, &holder)
                    .await?
                    .is_some_and(MemberRole::can_edit_tasks);
            if may_write {
                return Ok(None);
            }
            reason = RejectReason::NotAWriter;
        }
        Ok(Some(reason))
    }

    async fn key_list(&mut self, principal: &Principal) -> Result<KeyList, StoreError> {
        if let Some(list) = self.key_lists.get(principal) {
            return Ok(list.clone());
        }
        let list = key_list(self.txn, principal).await?;
        self.key_lists.insert(*principal, list.clone());
        Ok(list)
    }

    async fn last_record(&mut self, key: &KeyId) -> Result<Option<&SignatureRecord>, StoreError> {
        if !self.last_records.contains_key(key) {
            let row = item::Entity::find()
                .filter(item::Column::SpaceId.eq(self.space.0))
                .filter(item::Column::KeyId.eq(key.0.to_vec()))
                .order_by_desc(item::Column::RecordSeq)
                .one(self.txn)
                .await?;
            let record = row
                .map(|row| SignatureRecord::from_json_line(&row.record))
                .transpose()
                .map_err(|e| StoreError::Corrupt(e.to_string()))?;
            self.last_records.insert(*key, record);
        }
        Ok(self.last_records[key].as_ref())
    }

    async fn store(&mut self, item: &Item) -> Result<u64, StoreError> {
        let record = &item.record;
        self.row.last_seq += 1;
        let seq = self.row.last_seq;
        item::Entity::insert(item::ActiveModel {
            space_id: Set(self.space.0),
            seq: Set(seq),
            key_id: Set(record.key.0.to_vec()),
            record_seq: Set(to_db(record.seq)?),
            record: Set(record.to_json_line()),
            created_at: Set(now_ms()),
        })
        .exec_without_returning(self.txn)
        .await?;
        item_body::Entity::insert(new_body(self.storage_key, self.space, seq, item)?)
            .exec_without_returning(self.txn)
            .await?;
        let size = size_of(item);
        self.row.stored_bytes += size;
        self.room = self.room.map(|room| room - size);
        self.last_records.insert(record.key, Some(record.clone()));
        from_db(seq)
    }

    /// 変更 1 つか、履歴の引き受けに、サーバの持つ鍵で署名して預かる。
    /// 預かれない理由があれば返す
    pub(super) async fn sign_and_store(
        &mut self,
        secret: &SecretKey,
        signed: Signed<'_>,
    ) -> Result<Option<RejectReason>, StoreError> {
        let doc = SignedDocumentId(fixed(&self.row.doc)?);
        let previous = self.last_record(&secret.key_id()).await?;
        let (kind, hashes, body) = match signed {
            Signed::Change(change) => (
                RecordKind::Changes,
                vec![change.hash().0],
                vec![change.raw_bytes()],
            ),
            Signed::History(heads) => (RecordKind::Adopt, heads.to_vec(), Vec::new()),
        };
        let record = SignatureRecord::sign(secret, kind, doc, previous, hashes);
        let item = Item::readable(record, &body)?;
        let reason = self.check(&item).await?;
        if reason.is_none() {
            self.store(&item).await?;
        }
        Ok(reason)
    }

    /// 最後の通し番号と大きさを書く。確定は呼び出した側で行う
    pub(super) async fn finish(self) -> Result<(), StoreError> {
        space::Entity::update_many()
            .col_expr(space::Column::LastSeq, self.row.last_seq.into())
            .col_expr(space::Column::StoredBytes, self.row.stored_bytes.into())
            .filter(space::Column::Id.eq(self.space.0))
            .exec(self.txn)
            .await?;
        Ok(())
    }
}
