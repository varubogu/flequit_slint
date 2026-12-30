//! 置き場 1 つの方式の変更: 準備の受け付け、写し、検証、切り替え
//!
//! 荷は書き換えも削除もしないので、写しは「どこまで写したか」だけを覚えて続きから進める。書き込みは
//! `token` と `copied_seq` が変わっていないときだけ通り、同時に進めても、やめた写しの続きを書いても混ざらない。
//! ロックを取る順は、いつも置き場、進み具合の順。

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use flequit_infrastructure_automerge::signatures::{KeyRole, ReceiveKey};
use flequit_model::types::project_types::MemberRole;
use flequit_sync::api::{ChangeNeed, Preparation, WirePreviousKey};
use flequit_sync::{
    AccessList, AccessListDraft, ChangeReport, ContentMode, DocumentBuilder, Item, KeyRing,
    KeyWrap, Principal, SpaceId, SyncError,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbErr, EntityTrait, IntoActiveModel,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};
use uuid::Uuid;

use super::content::{COPY_DIFFERS, SOURCE_DAMAGED, parse_mode};
use super::entities::{
    access_list, item, item_body, previous_key, space, space_change, space_member,
};
use super::items::new_body;
use super::notices::Topic;
use super::principals::key_list;
use super::readable::forget_assembled;
use super::space_keys::{check_size, delete_keys, insert_wraps, previous_keys, recipients};
use super::spaces::{check_writers, current_access, parse_access, role_in, write_access};
use super::{Store, StoreError, StoredItem, from_db, lock_space, now_ms, to_db};

/// 置き場の進み具合
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Stage {
    Copying,
    /// 写しは確かめた。端末が鍵を開けて確かめるのを待っている
    Verified,
    Ready,
    /// 作り直しても合わないので止めた
    Stopped,
    Switched,
    /// やめた。サーバの知った鍵を、所有者がまだ替えていない
    Canceled,
}

impl Stage {
    /// 切り替える前の状態
    pub(super) const UNDER_WAY: [Self; 4] =
        [Self::Copying, Self::Verified, Self::Ready, Self::Stopped];

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Copying => "copying",
            Self::Verified => "verified",
            Self::Ready => "ready",
            Self::Stopped => "stopped",
            Self::Switched => "switched",
            Self::Canceled => "canceled",
        }
    }

    pub(super) fn of(change: &space_change::Model) -> Result<Self, StoreError> {
        Self::UNDER_WAY
            .into_iter()
            .chain([Self::Switched, Self::Canceled])
            .find(|stage| stage.as_str() == change.stage)
            .ok_or_else(|| StoreError::Corrupt("unknown stage of a space".into()))
    }
}

/// 変換の速さと、残しておく空き容量
#[derive(Clone, Copy, Debug)]
pub struct ConversionLimits {
    /// 1 度に書く荷の数と、量の目安。書く間はほかの要求が待つ。確かめるときに読む分も、これで区切る
    pub batch_items: u64,
    pub batch_bytes: usize,
    pub bytes_per_second: u64,
    pub spare_bytes: u64,
}

impl Default for ConversionLimits {
    fn default() -> Self {
        Self {
            batch_items: 64,
            batch_bytes: 1024 * 1024,
            bytes_per_second: 16 * 1024 * 1024,
            spare_bytes: 256 * 1024 * 1024,
        }
    }
}

/// 変換を 1 巡した結果
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Progress {
    /// 目標と違う方式の置き場がある
    pub is_changing: bool,
    /// 何かを進めた。続けて呼ぶ
    pub did_work: bool,
}

/// 切り替えの結果
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct SwitchReport {
    pub switched: u64,
    /// 残した置き場。用意ができ次第、自動で切り替わる
    pub left: u64,
    /// 送信を待たせた時間のうち、最も長かったもの
    pub longest_wait: Duration,
}

/// 写しの続きを、切り替えのロックの中で写す荷の数の上限
const LAST_ITEMS: i64 = 200;
/// 追い付くのを待つ回数
const SWITCH_ATTEMPTS: usize = 5;

/// 荷が開かないか、合わない
#[derive(Debug)]
enum Fault {
    Source(String),
    Copy(String),
    Store(StoreError),
}

impl<E: Into<StoreError>> From<E> for Fault {
    fn from(error: E) -> Self {
        Self::Store(error.into())
    }
}

/// 進めている置き場
struct Work {
    space: SpaceId,
    mode: ContentMode,
    target: ContentMode,
    ring: KeyRing,
    change: space_change::Model,
}

/// 進んでいる方式の変更の様子（`GET /v1/spaces/{id}/mode-change`）
pub struct ChangeInfo {
    pub target: ContentMode,
    pub server_key: ReceiveKey,
    pub next_epoch: u32,
    pub prepared: Option<(Preparation, Option<StoredItem>)>,
}

fn parse_preparation(change: &space_change::Model) -> Result<Preparation, StoreError> {
    serde_json::from_str(&change.preparation).map_err(|e| StoreError::Corrupt(e.to_string()))
}

fn prepared_list(preparation: &Preparation) -> Result<AccessList, SyncError> {
    AccessList::from_json(&preparation.list.to_string())
}

fn parse_wraps(preparation: &Preparation) -> Result<Vec<KeyWrap>, SyncError> {
    preparation
        .keys
        .iter()
        .flat_map(|keys| &keys.wraps)
        .map(|wrap| wrap.parse())
        .collect()
}

pub(super) async fn delete_bodies(
    txn: &impl ConnectionTrait,
    space: SpaceId,
    mode: &str,
) -> Result<(), StoreError> {
    item_body::Entity::delete_many()
        .filter(item_body::Column::SpaceId.eq(space.0))
        .filter(item_body::Column::Mode.eq(mode))
        .exec(txn)
        .await?;
    Ok(())
}

/// 所有者がサーバの知らない鍵に替えたので、覚えておく必要がなくなった
pub(super) async fn forget_exposed_key(
    txn: &impl ConnectionTrait,
    space: SpaceId,
) -> Result<(), StoreError> {
    space_change::Entity::delete_many()
        .filter(space_change::Column::SpaceId.eq(space.0))
        .filter(space_change::Column::Stage.eq(Stage::Canceled.as_str()))
        .exec(txn)
        .await?;
    Ok(())
}

/// `change` の準備が、今の目標と、今読める人に対するものか
pub(super) async fn is_current(
    db: &impl ConnectionTrait,
    row: &space::Model,
    change: &space_change::Model,
    target: ContentMode,
    known: &mut HashMap<Principal, BTreeSet<ReceiveKey>>,
) -> Result<bool, StoreError> {
    if row.mode == target.as_str()
        || change.target != target.as_str()
        || Some(change.access_seq) != row.access_seq
        || !Stage::UNDER_WAY.contains(&Stage::of(change)?)
    {
        return Ok(false);
    }
    let space = SpaceId(row.id);
    let has_left = space_member::Entity::find()
        .filter(space_member::Column::SpaceId.eq(row.id))
        .filter(space_member::Column::HasLeft.eq(true))
        .count(db)
        .await?;
    if has_left > 0 {
        return Ok(false);
    }
    if target == ContentMode::Readable {
        return Ok(true);
    }
    // 端末が増えたか減ったら、切り替えた後の鍵も作り直す
    let preparation = parse_preparation(change)?;
    let wrapped: BTreeSet<_> = parse_wraps(&preparation)?
        .into_iter()
        .map(|wrap| wrap.recipient)
        .collect();
    let owner = prepared_list(&preparation)?.access.owner;
    Ok(wrapped == recipients(db, space, MemberRole::Owner, &owner, known).await?)
}

/// 方式の変更のために、`role` の人の端末にしてほしいこと
pub(super) async fn change_need(
    db: &impl ConnectionTrait,
    row: &space::Model,
    target: ContentMode,
    role: MemberRole,
    known: &mut HashMap<Principal, BTreeSet<ReceiveKey>>,
) -> Result<Option<ChangeNeed>, StoreError> {
    let is_owner = role == MemberRole::Owner;
    if row.mode == target.as_str() && row.mode == ContentMode::Readable.as_str() {
        return Ok(None);
    }
    let change = space_change::Entity::find_by_id(row.id).one(db).await?;
    if row.mode == target.as_str() {
        let is_exposed = change.is_some_and(|change| change.stage == Stage::Canceled.as_str());
        return Ok((is_owner && is_exposed).then_some(ChangeNeed::RenewKey));
    }
    if let Some(change) = &change
        && is_current(db, row, change, target, known).await?
    {
        return Ok((Stage::of(change)? == Stage::Verified).then_some(ChangeNeed::Confirm));
    }
    Ok(is_owner.then_some(ChangeNeed::Prepare))
}

/// まだ使っていない鍵の世代
async fn next_epoch(db: &impl ConnectionTrait, space: SpaceId) -> Result<u32, StoreError> {
    let lists = access_list::Entity::find()
        .filter(access_list::Column::SpaceId.eq(space.0))
        .all(db)
        .await?;
    let mut last = 0;
    for list in lists {
        let epoch = parse_access(&list.list)?.access.key_epoch;
        last = last.max(epoch.map_or(0, |key| key.epoch));
    }
    last.checked_add(1)
        .ok_or_else(|| StoreError::Corrupt("the key epochs are used up".into()))
}

impl Store {
    /// 方式の変更の様子。変更していない置き場では `OtherMode`
    pub async fn mode_change(
        &self,
        actor: &Principal,
        space: SpaceId,
    ) -> Result<ChangeInfo, StoreError> {
        role_in(&self.db, space, actor)
            .await?
            .ok_or(StoreError::NotFound)?;
        let row = space::Entity::find_by_id(space.0)
            .one(&self.db)
            .await?
            .ok_or(StoreError::NotFound)?;
        let target = self.content().await?.target;
        if row.mode == target.as_str() {
            return Err(StoreError::OtherMode);
        }
        let change = space_change::Entity::find_by_id(space.0)
            .one(&self.db)
            .await?;
        let prepared = match change {
            Some(change)
                if is_current(&self.db, &row, &change, target, &mut HashMap::new()).await? =>
            {
                let sample = self.copied_item(space, &change).await?;
                Some((parse_preparation(&change)?, sample))
            }
            _ => None,
        };
        Ok(ChangeInfo {
            target,
            server_key: self.conversion_secret().await?.public_key(),
            next_epoch: next_epoch(&self.db, space).await?,
            prepared,
        })
    }

    /// 写しの最後の荷
    async fn copied_item(
        &self,
        space: SpaceId,
        change: &space_change::Model,
    ) -> Result<Option<StoredItem>, StoreError> {
        let seq = change.copied_seq;
        let row = item::Entity::find_by_id((space.0, seq))
            .one(&self.db)
            .await?;
        let body = item_body::Entity::find_by_id((space.0, seq, change.target.clone()))
            .one(&self.db)
            .await?;
        match (row, body) {
            (Some(row), Some(body)) => self.restore(space, &row, body).map(Some),
            _ => Ok(None),
        }
    }

    /// 所有者の準備を預かる。切り替えるまで、今の一覧と荷には影響しない
    pub async fn prepare_mode_change(
        &self,
        actor: &Principal,
        space: SpaceId,
        preparation: &Preparation,
    ) -> Result<(), StoreError> {
        let target = self.content().await?.target;
        let txn = self.db.begin().await?;
        let row = lock_space(&txn, space).await?;
        match role_in(&txn, space, actor).await? {
            Some(MemberRole::Owner) => {}
            Some(_) => return Err(StoreError::NotAllowed("only the owner prepares a space")),
            None => return Err(StoreError::NotFound),
        }
        if row.mode == target.as_str() {
            return Err(StoreError::OtherMode);
        }
        let mut known = HashMap::new();
        if let Some(change) = space_change::Entity::find_by_id(space.0).one(&txn).await?
            && is_current(&txn, &row, &change, target, &mut known).await?
        {
            // 所有者の別の端末が先に済ませた
            return Ok(());
        }
        let current = current_access(&txn, &row)
            .await?
            .ok_or(StoreError::NotFound)?;
        let list = prepared_list(preparation)?;
        if !list.follows(Some(&current)) {
            return Err(StoreError::StaleAccess);
        }
        let same_people = AccessListDraft {
            content: target,
            key_epoch: list.access.key_epoch,
            ..current.access.clone()
        };
        if list.access != same_people {
            return Err(StoreError::Invalid(
                "the prepared list changes nothing but the mode".into(),
            ));
        }
        check_writers(&txn, actor, &list).await?;

        let (epoch, wrap) = preparation.key.parse()?;
        match list.access.key_epoch {
            Some(after) => {
                let next = next_epoch(&txn, space).await?;
                let previous = preparation
                    .keys
                    .as_ref()
                    .and_then(|keys| keys.previous.as_ref())
                    .map(WirePreviousKey::parse)
                    .transpose()?;
                let is_in_order = epoch.epoch == next
                    && next.checked_add(1) == Some(after.epoch)
                    && previous.as_ref().is_some_and(|key| key.epoch == next);
                if !is_in_order {
                    return Err(StoreError::StaleAccess);
                }
                let wraps = parse_wraps(preparation)?;
                for bytes in wraps
                    .iter()
                    .map(|wrap| &wrap.wrap)
                    .chain(previous.iter().map(|key| &key.sealed))
                {
                    check_size(bytes)?;
                }
                let wrapped: BTreeSet<_> = wraps.iter().map(|wrap| wrap.recipient).collect();
                if wrapped != recipients(&txn, space, MemberRole::Owner, actor, &mut known).await? {
                    return Err(StoreError::Invalid(
                        "a new key comes with a wrap for each device that may read".into(),
                    ));
                }
            }
            None => {
                if current.access.key_epoch != Some(epoch) || preparation.keys.is_some() {
                    return Err(StoreError::OldKey);
                }
            }
        }
        check_size(&wrap.wrap)?;
        let text =
            serde_json::to_string(preparation).map_err(|e| StoreError::Invalid(e.to_string()))?;
        let change = space_change::Model {
            space_id: space.0,
            token: Uuid::new_v4(),
            target: target.as_str().into(),
            stage: Stage::Copying.as_str().into(),
            access_seq: to_db(current.seq)?,
            preparation: text,
            copied_seq: 0,
            verified_seq: 0,
            has_failed: false,
            problem: None,
            switched_at: None,
        };
        if self.open_ring(&txn, &row, &change).await?.is_none() {
            return Err(StoreError::Invalid(
                "the key for the conversion does not open".into(),
            ));
        }
        delete_bodies(&txn, space, target.as_str()).await?;
        space_change::Entity::delete_by_id(space.0)
            .exec(&txn)
            .await?;
        space_change::Entity::insert(change.into_active_model())
            .exec_without_returning(&txn)
            .await?;
        self.commit(txn, [Topic::Space(space)]).await?;
        Ok(())
    }

    /// 切り替えた後の鍵で写しを開けたという、読める人の端末の報告
    pub async fn confirm_mode_change(
        &self,
        actor: &Principal,
        space: SpaceId,
        report: &ChangeReport,
    ) -> Result<(), StoreError> {
        let target = self.content().await?.target;
        let txn = self.db.begin().await?;
        let row = lock_space(&txn, space).await?;
        role_in(&txn, space, actor)
            .await?
            .ok_or(StoreError::NotFound)?;
        let change = space_change::Entity::find_by_id(space.0)
            .one(&txn)
            .await?
            .ok_or(StoreError::StaleAccess)?;
        let is_waiting = is_current(&txn, &row, &change, target, &mut HashMap::new()).await?
            && matches!(Stage::of(&change)?, Stage::Verified | Stage::Ready);
        let list = match is_waiting {
            true => prepared_list(&parse_preparation(&change)?)?,
            false => return Err(StoreError::StaleAccess),
        };
        if list.hash() != report.list {
            return Err(StoreError::StaleAccess);
        }
        let is_signed = key_list(&txn, actor)
            .await?
            .key(&report.key)
            .is_some_and(|key| {
                key.role == KeyRole::Device
                    && key.cutoff.is_none()
                    && report.verify(space, &key.public_key)
            });
        let has_opened = (report.opened == 0) == (change.copied_seq == 0)
            && to_db(report.opened)? <= change.copied_seq;
        if !is_signed || !has_opened {
            return Err(StoreError::Invalid(
                "the report is not from a device that opened the copy".into(),
            ));
        }
        space_change::Entity::update_many()
            .col_expr(space_change::Column::Stage, Stage::Ready.as_str().into())
            .filter(space_change::Column::SpaceId.eq(space.0))
            .filter(space_change::Column::Stage.eq(Stage::Verified.as_str()))
            .exec(&txn)
            .await?;
        self.commit(txn, [Topic::Space(space)]).await?;
        Ok(())
    }

    /// 変換に使う鍵を開ける。サーバの受け取り鍵が替わっていれば `None`
    async fn open_ring(
        &self,
        db: &impl ConnectionTrait,
        row: &space::Model,
        change: &space_change::Model,
    ) -> Result<Option<KeyRing>, StoreError> {
        let Some(secret) = self.stored_conversion_secret(db).await? else {
            return Ok(None);
        };
        let (epoch, wrap) = parse_preparation(change)?.key.parse()?;
        let space = SpaceId(row.id);
        let previous = match parse_mode(&row.mode)? {
            ContentMode::Sealed => previous_keys(db, space).await?,
            ContentMode::Readable => Vec::new(),
        };
        Ok(KeyRing::open(space, &epoch, &[wrap], &previous, &secret))
    }

    /// 変換を 1 巡進める。`worker` はこのサーバの印。ほかのサーバが進めている間は何もしない
    pub async fn convert(
        &self,
        worker: Uuid,
        limits: &ConversionLimits,
    ) -> Result<Progress, StoreError> {
        let target = self.content().await?.target;
        let mut progress = Progress {
            is_changing: self.spaces_left(target).await? > 0,
            did_work: false,
        };
        if !progress.is_changing {
            return Ok(progress);
        }
        let Some(state) = self.lease(worker).await? else {
            return Ok(progress);
        };
        self.drop_stale_changes(state.target).await?;
        if state.is_paused {
            return Ok(progress);
        }
        for change in self.changes_to(state.target).await? {
            let Some(row) = space::Entity::find_by_id(change.space_id)
                .one(&self.db)
                .await?
            else {
                continue;
            };
            if !is_current(&self.db, &row, &change, state.target, &mut HashMap::new()).await? {
                continue;
            }
            progress.did_work |= self.advance(&row, change, limits, Some(worker)).await?;
        }
        if state.content == state.target {
            let report = self.switch_ready(state.target, limits).await?;
            progress.did_work |= report.switched > 0;
        }
        Ok(progress)
    }

    /// 目標の方式へ進めている、止まっていない置き場
    async fn changes_to(
        &self,
        target: ContentMode,
    ) -> Result<Vec<space_change::Model>, StoreError> {
        let stages = [Stage::Copying, Stage::Verified, Stage::Ready];
        Ok(space_change::Entity::find()
            .filter(space_change::Column::Target.eq(target.as_str()))
            .filter(space_change::Column::Stage.is_in(stages.map(Stage::as_str)))
            .order_by_asc(space_change::Column::SpaceId)
            .all(&self.db)
            .await?)
    }

    /// 担当の期限を延ばし、運営者が止めたり目標を戻したりしていないかを見る。命令で進めているときは担当が無い
    async fn may_go_on(
        &self,
        worker: Option<Uuid>,
        target: ContentMode,
    ) -> Result<bool, StoreError> {
        let Some(worker) = worker else {
            return Ok(true);
        };
        let now = self.lease(worker).await?;
        Ok(now.is_some_and(|now| !now.is_paused && now.target == target))
    }

    /// 1 つの置き場を、`row` の時点の最後の荷まで写して確かめる。進めたら `true`
    async fn advance(
        &self,
        row: &space::Model,
        change: space_change::Model,
        limits: &ConversionLimits,
        worker: Option<Uuid>,
    ) -> Result<bool, StoreError> {
        let token = change.token;
        let is_settled = change.stage != Stage::Copying.as_str();
        if is_settled && change.copied_seq >= row.last_seq && change.verified_seq >= row.last_seq {
            return Ok(false);
        }
        let Some(mut work) = self.work(row, change).await? else {
            // 所有者に預け直してもらう
            space_change::Entity::delete_many()
                .filter(space_change::Column::SpaceId.eq(row.id))
                .filter(space_change::Column::Token.eq(token))
                .exec(&self.db)
                .await?;
            self.announce(Topic::Space(SpaceId(row.id))).await?;
            return Ok(true);
        };
        match self.follow(row, &mut work, limits, worker).await {
            Ok(did_work) => Ok(did_work),
            Err(fault) => self.fail(&work, fault).await.map(|()| true),
        }
    }

    async fn work(
        &self,
        row: &space::Model,
        change: space_change::Model,
    ) -> Result<Option<Work>, StoreError> {
        let ring = self.open_ring(&self.db, row, &change).await?;
        Ok(match ring {
            None => None,
            Some(ring) => Some(Work {
                space: SpaceId(row.id),
                mode: parse_mode(&row.mode)?,
                target: parse_mode(&change.target)?,
                ring,
                change,
            }),
        })
    }

    async fn follow(
        &self,
        row: &space::Model,
        work: &mut Work,
        limits: &ConversionLimits,
        worker: Option<Uuid>,
    ) -> Result<bool, Fault> {
        if work.change.copied_seq == 0 && row.last_seq > 0 {
            if !self.has_room(work, limits).await? {
                self.set_content_problem(Some(NOT_ENOUGH_SPACE)).await?;
                return Ok(false);
            }
            self.set_content_problem(None).await?;
        }
        while work.change.copied_seq < row.last_seq {
            let started = Instant::now();
            let txn = self.db.begin().await?;
            if !claim(&txn, &work.change).await? {
                return Ok(true);
            }
            if work.change.copied_seq == 0 {
                // やり直しなら、前の写しが残っている
                delete_bodies(&txn, work.space, work.target.as_str()).await?;
            }
            let bytes = self
                .copy_batch(
                    &txn,
                    work,
                    row.last_seq,
                    limits.batch_items,
                    limits.batch_bytes,
                )
                .await?;
            txn.commit().await?;
            let budget = Duration::from_secs_f64(bytes as f64 / limits.bytes_per_second as f64);
            // 続けて書き込みを独り占めしない
            tokio::time::sleep(budget.max(started.elapsed())).await;
            if !self.may_go_on(worker, work.target).await? {
                return Ok(true);
            }
        }
        let copied = work.change.copied_seq;
        let stage = if work.change.stage == Stage::Copying.as_str() {
            self.verify_all(work, copied, limits).await?;
            match work.target {
                ContentMode::Sealed => Stage::Verified,
                ContentMode::Readable => Stage::Ready,
            }
        } else {
            self.verify(
                &self.db,
                work,
                work.change.verified_seq,
                copied,
                limits,
                None,
            )
            .await?;
            Stage::of(&work.change)?
        };
        // 確かめている間に端末の報告が届いていれば、`Ready` のまま
        let mut update = space_change::Entity::update_many()
            .col_expr(space_change::Column::VerifiedSeq, copied.into())
            .filter(space_change::Column::SpaceId.eq(work.space.0))
            .filter(space_change::Column::Token.eq(work.change.token));
        if work.change.stage == Stage::Copying.as_str() {
            update = update.col_expr(space_change::Column::Stage, stage.as_str().into());
        }
        update.exec(&self.db).await?;
        if stage == Stage::Verified && work.change.stage == Stage::Copying.as_str() {
            // 写しを開けることを、端末に確かめてもらう
            self.announce(Topic::Space(work.space)).await?;
        }
        work.change.verified_seq = copied;
        Ok(true)
    }

    /// 合わなかった写しを捨てて、1 度だけ作り直す。元の荷が壊れているか、また合わなければ止める
    async fn fail(&self, work: &Work, fault: Fault) -> Result<(), StoreError> {
        let (reason, problem) = match fault {
            Fault::Store(error) => return Err(error),
            Fault::Source(reason) => (reason, SOURCE_DAMAGED),
            Fault::Copy(reason) => (reason, COPY_DIFFERS),
        };
        let is_retried = problem == COPY_DIFFERS && !work.change.has_failed;
        tracing::error!(space = %work.space.0, %reason, problem, is_retried, "a converted space is not right");
        let stage = if is_retried {
            Stage::Copying
        } else {
            Stage::Stopped
        };
        space_change::Entity::update_many()
            .col_expr(space_change::Column::Stage, stage.as_str().into())
            .col_expr(space_change::Column::Token, Uuid::new_v4().into())
            .col_expr(space_change::Column::CopiedSeq, 0.into())
            .col_expr(space_change::Column::VerifiedSeq, 0.into())
            .col_expr(space_change::Column::HasFailed, true.into())
            .col_expr(
                space_change::Column::Problem,
                Expr::value((!is_retried).then(|| problem.to_string())),
            )
            .filter(space_change::Column::SpaceId.eq(work.space.0))
            .filter(space_change::Column::Token.eq(work.change.token))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    /// 写しを書く空きがあるか。PostgreSQL の空きはサーバからは分からないので、いつも書く
    async fn has_room(&self, work: &Work, limits: &ConversionLimits) -> Result<bool, StoreError> {
        let Some(file) = &self.file else {
            return Ok(true);
        };
        let folder = file.parent().filter(|path| !path.as_os_str().is_empty());
        let free = match fs4::available_space(folder.unwrap_or(std::path::Path::new("."))) {
            Ok(free) => free,
            Err(error) => {
                tracing::warn!(%error, "cannot tell the free disk space");
                return Ok(true);
            }
        };
        let size: Option<Option<i64>> = item_body::Entity::find()
            .select_only()
            .column_as(Expr::cust("CAST(SUM(LENGTH(body)) AS BIGINT)"), "size")
            .filter(item_body::Column::SpaceId.eq(work.space.0))
            .filter(item_body::Column::Mode.eq(work.mode.as_str()))
            .into_tuple()
            .one(&self.db)
            .await?;
        let size = u64::try_from(size.flatten().unwrap_or(0)).unwrap_or(0);
        // 書き込みの記録（WAL）にも同じくらい要る
        Ok(free >= size.saturating_mul(2).saturating_add(limits.spare_bytes))
    }

    /// 荷を読んで、封をしていない形にする。開けないか、記録と合わなければその理由
    fn open_item(
        &self,
        work: &Work,
        row: &item::Model,
        body: item_body::Model,
    ) -> Result<Item, String> {
        let is_sealed = body.mode == ContentMode::Sealed.as_str();
        let stored = self
            .restore(work.space, row, body)
            .map_err(|e| e.to_string())?;
        let item = match is_sealed {
            true => work.ring.unseal(stored.item).map_err(|e| e.to_string())?,
            false => stored.item,
        };
        item.check_readable().map_err(|e| e.to_string())?;
        Ok(item)
    }

    /// 続きの荷を写し、写した本体の量を返す。`txn` は `space_changes` の行をすでに書いている
    async fn copy_batch(
        &self,
        txn: &impl ConnectionTrait,
        work: &mut Work,
        until: i64,
        items: u64,
        bytes: usize,
    ) -> Result<usize, Fault> {
        let rows = item::Entity::find()
            .filter(item::Column::SpaceId.eq(work.space.0))
            .filter(item::Column::Seq.gt(work.change.copied_seq))
            .filter(item::Column::Seq.lte(until))
            .order_by_asc(item::Column::Seq)
            .limit(items.max(1))
            .all(txn)
            .await?;
        if rows.is_empty() {
            return Err(Fault::Source("an item is missing".into()));
        }
        let mut size = 0;
        for row in rows {
            let body = body_of(txn, work.space, row.seq, work.mode)
                .await?
                .ok_or_else(|| Fault::Source(format!("item {} has no body", row.seq)))?;
            let item = self
                .open_item(work, &row, body)
                .map_err(|e| Fault::Source(format!("item {}: {e}", row.seq)))?;
            let item = match work.target {
                ContentMode::Sealed => work.ring.seal(item),
                ContentMode::Readable => item,
            };
            size += item.body.bytes().len();
            item_body::Entity::insert(new_body(&self.key, work.space, row.seq, &item)?)
                .exec_without_returning(txn)
                .await?;
            work.change.copied_seq = row.seq;
            if size >= bytes {
                break;
            }
        }
        space_change::Entity::update_many()
            .col_expr(
                space_change::Column::CopiedSeq,
                work.change.copied_seq.into(),
            )
            .filter(space_change::Column::SpaceId.eq(work.space.0))
            .exec(txn)
            .await?;
        Ok(size)
    }

    /// 初めから `until` までを読み直して確かめる: 1 つずつの比べ合わせ、数、組み立てた文書
    async fn verify_all(
        &self,
        work: &Work,
        until: i64,
        limits: &ConversionLimits,
    ) -> Result<(), Fault> {
        let mut documents = (DocumentBuilder::default(), DocumentBuilder::default());
        self.verify(&self.db, work, 0, until, limits, Some(&mut documents))
            .await?;
        let copies = item_body::Entity::find()
            .filter(item_body::Column::SpaceId.eq(work.space.0))
            .filter(item_body::Column::Mode.eq(work.target.as_str()))
            .filter(item_body::Column::Seq.lte(until))
            .count(&self.db)
            .await?;
        if copies != from_db(until)? {
            return Err(Fault::Copy(format!("{copies} copies of {until} items")));
        }
        if documents.0.digest() != documents.1.digest() {
            return Err(Fault::Copy("the documents differ".into()));
        }
        Ok(())
    }

    /// `after` より後、`until` までの荷を読み直し、新旧の本体がどちらも記録に合い、同じ中身であることを確かめる
    async fn verify(
        &self,
        db: &impl ConnectionTrait,
        work: &Work,
        after: i64,
        until: i64,
        limits: &ConversionLimits,
        mut documents: Option<&mut (DocumentBuilder, DocumentBuilder)>,
    ) -> Result<(), Fault> {
        let mut last = after;
        while last < until {
            let rows = item::Entity::find()
                .filter(item::Column::SpaceId.eq(work.space.0))
                .filter(item::Column::Seq.gt(last))
                .filter(item::Column::Seq.lte(until))
                .order_by_asc(item::Column::Seq)
                .limit(limits.batch_items.max(1))
                .all(db)
                .await?;
            if rows.is_empty() {
                return Err(Fault::Source(format!("the items after {last} are missing")));
            }
            // 1 件ずつ読むと、SQLite では問い合わせのたびに書き込みの後ろへ並び、荷が届く速さに追い付けない。
            // 本体の量で区切った残りは、次の回に読む
            let (end, mut bodies) = bodies_of(db, work, last, &rows, limits.batch_bytes).await?;
            for row in rows.into_iter().take_while(|row| row.seq <= end) {
                let seq = row.seq;
                if seq != last + 1 {
                    return Err(Fault::Source(format!("item {} is missing", last + 1)));
                }
                let old = bodies
                    .remove(&(seq, work.mode.as_str()))
                    .ok_or_else(|| Fault::Source(format!("item {seq} has no body")))?;
                let old = self
                    .open_item(work, &row, old)
                    .map_err(|e| Fault::Source(format!("item {seq}: {e}")))?;
                let new = bodies
                    .remove(&(seq, work.target.as_str()))
                    .ok_or_else(|| Fault::Copy(format!("item {seq} has no copy")))?;
                let new = self
                    .open_item(work, &row, new)
                    .map_err(|e| Fault::Copy(format!("item {seq}: {e}")))?;
                if old != new {
                    return Err(Fault::Copy(format!("item {seq} differs")));
                }
                if let Some((before, after)) = documents.as_deref_mut() {
                    before.add(&old).map_err(|e| Fault::Source(e.to_string()))?;
                    after.add(&new).map_err(|e| Fault::Copy(e.to_string()))?;
                }
                last = seq;
            }
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    /// 用意のできた置き場をすべて切り替える
    pub(super) async fn switch_ready(
        &self,
        target: ContentMode,
        limits: &ConversionLimits,
    ) -> Result<SwitchReport, StoreError> {
        let mut report = SwitchReport::default();
        for change in self.changes_to(target).await? {
            if change.stage != Stage::Ready.as_str() {
                continue;
            }
            if let Some(wait) = self.switch_space(change.space_id, target, limits).await? {
                report.switched += 1;
                report.longest_wait = report.longest_wait.max(wait);
            }
        }
        report.left = self.spaces_left(target).await?;
        Ok(report)
    }

    /// まだ `target` の方式でない置き場の数
    async fn spaces_left(&self, target: ContentMode) -> Result<u64, StoreError> {
        Ok(space::Entity::find()
            .filter(space::Column::AccessSeq.is_not_null())
            .filter(space::Column::Mode.ne(target.as_str()))
            .count(&self.db)
            .await?)
    }

    /// 置き場を 1 つ切り替え、送信を待たせた時間を返す。まだ切り替えられなければ、変えずに `None`
    async fn switch_space(
        &self,
        id: Uuid,
        target: ContentMode,
        limits: &ConversionLimits,
    ) -> Result<Option<Duration>, StoreError> {
        // 全体を確かめ終えた写し
        let mut checked = None;
        for _ in 0..SWITCH_ATTEMPTS {
            // 荷が届き続けていても、残りが数件になるまで先に追い付いておく
            let Some((row, change)) = self.ready_change(&self.db, id, target).await? else {
                return Ok(None);
            };
            self.advance(&row, change, limits, None).await?;
            let Some((row, change)) = self.ready_change(&self.db, id, target).await? else {
                return Ok(None);
            };
            let Some(mut work) = self.work(&row, change).await? else {
                return Ok(None);
            };
            // 前に確かめた後で壊れたものも見つけるよう、全体をもう一度確かめる。この間は送信を待たせない。
            // その間に荷が多く届いてやり直すときは、増えた分だけ（`advance` が確かめる）にする。毎回初めから
            // 確かめると、荷の多い置き場では追い付けない
            if checked != Some(work.change.token) {
                if let Err(fault) = self
                    .verify_all(&work, work.change.verified_seq, limits)
                    .await
                {
                    self.fail(&work, fault).await?;
                    return Ok(None);
                }
                checked = Some(work.change.token);
            }
            match self.try_switch(&mut work, target, limits).await {
                Ok(Some(wait)) => return Ok(Some(wait)),
                Ok(None) => {}
                Err(fault) => {
                    self.fail(&work, fault).await?;
                    return Ok(None);
                }
            }
        }
        Ok(None)
    }

    async fn ready_change(
        &self,
        db: &impl ConnectionTrait,
        id: Uuid,
        target: ContentMode,
    ) -> Result<Option<(space::Model, space_change::Model)>, StoreError> {
        let row = space::Entity::find_by_id(id).one(db).await?;
        let change = space_change::Entity::find_by_id(id).one(db).await?;
        let (Some(row), Some(change)) = (row, change) else {
            return Ok(None);
        };
        let is_ready = change.stage == Stage::Ready.as_str()
            && is_current(db, &row, &change, target, &mut HashMap::new()).await?;
        Ok(is_ready.then_some((row, change)))
    }

    /// 荷の受け付けと同じ直列化の中で、残りを写して確かめ、預かった一覧を有効にする
    ///
    /// 状況が変わっていれば何もせず `None`。
    async fn try_switch(
        &self,
        work: &mut Work,
        target: ContentMode,
        limits: &ConversionLimits,
    ) -> Result<Option<Duration>, Fault> {
        let txn = self.db.begin().await?;
        let locked = match lock_space(&txn, work.space).await {
            Err(StoreError::NotFound) => return Ok(None),
            other => other?,
        };
        let started = Instant::now();
        // 運営者が目標を戻した直後かもしれない
        if self.target_in(&txn).await? != target {
            return Ok(None);
        }
        let Some((row, change)) = self.ready_change(&txn, work.space.0, target).await? else {
            return Ok(None);
        };
        if change.token != work.change.token || locked.last_seq - change.copied_seq > LAST_ITEMS {
            return Ok(None);
        }
        // ほかのサーバが写しを進めていても、ここまでに確かめた続きから
        let verified = work.change.verified_seq;
        work.change = change;
        claim(&txn, &work.change).await?;
        while work.change.copied_seq < row.last_seq {
            self.copy_batch(&txn, work, row.last_seq, LAST_ITEMS as u64, usize::MAX)
                .await?;
        }
        self.verify(&txn, work, verified, row.last_seq, limits, None)
            .await?;
        let copies = item_body::Entity::find()
            .filter(item_body::Column::SpaceId.eq(work.space.0))
            .filter(item_body::Column::Mode.eq(target.as_str()))
            .count(&txn)
            .await?;
        if copies != from_db(row.last_seq)? {
            return Err(Fault::Copy(format!(
                "{copies} copies of {} items",
                row.last_seq
            )));
        }
        self.activate(&txn, &row, work).await?;
        self.commit(txn, [Topic::Space(work.space)]).await?;
        tracing::info!(space = %work.space.0, target = target.as_str(), "switched a space");
        Ok(Some(started.elapsed()))
    }

    async fn target_in(&self, txn: &impl ConnectionTrait) -> Result<ContentMode, StoreError> {
        use super::entities::content_state;

        let state = content_state::Entity::find()
            .one(txn)
            .await?
            .ok_or_else(|| StoreError::Corrupt("the content state is missing".into()))?;
        parse_mode(&state.target)
    }

    /// 預かっていた一覧と鍵を有効にし、置き場の方式を変える
    async fn activate(
        &self,
        txn: &impl ConnectionTrait,
        row: &space::Model,
        work: &Work,
    ) -> Result<(), StoreError> {
        let preparation = parse_preparation(&work.change)?;
        let list = prepared_list(&preparation)?;
        if !list.follows(current_access(txn, row).await?.as_ref()) {
            return Err(StoreError::StaleAccess);
        }
        space::Entity::update_many()
            .col_expr(space::Column::Mode, work.target.as_str().into())
            .filter(space::Column::Id.eq(row.id))
            .exec(txn)
            .await?;
        write_access(txn, &list, &list.access.owner).await?;
        if work.target == ContentMode::Sealed {
            // サーバが読める写しを残さない。戻したときは、荷からもう一度組み立てる
            forget_assembled(txn, work.space).await?;
            // 前に封をしていたときの鍵が残っているかもしれない
            delete_keys(txn, work.space).await?;
            let owner = list.access.owner;
            let recipients = recipients(
                txn,
                work.space,
                MemberRole::Owner,
                &owner,
                &mut HashMap::new(),
            )
            .await?;
            insert_wraps(txn, work.space, &parse_wraps(&preparation)?, &recipients).await?;
            let previous = preparation.keys.and_then(|keys| keys.previous);
            if let Some(previous) = previous {
                let previous = previous.parse()?;
                previous_key::Entity::insert(previous_key::ActiveModel {
                    space_id: Set(work.space.0),
                    epoch: Set(previous.epoch.into()),
                    sealed: Set(previous.sealed),
                })
                .exec_without_returning(txn)
                .await?;
            }
        }
        space_change::ActiveModel {
            space_id: Set(work.space.0),
            stage: Set(Stage::Switched.as_str().into()),
            switched_at: Set(Some(now_ms())),
            ..Default::default()
        }
        .update(txn)
        .await?;
        Ok(())
    }
}

/// [`super::ContentState::problem`] の値
const NOT_ENOUGH_SPACE: &str = "not_enough_disk_space";

async fn body_of(
    db: &impl ConnectionTrait,
    space: SpaceId,
    seq: i64,
    mode: ContentMode,
) -> Result<Option<item_body::Model>, DbErr> {
    item_body::Entity::find_by_id((space.0, seq, mode.as_str().to_string()))
        .one(db)
        .await
}

/// `rows`（`after` より後の荷）の新旧の本体と、読んだ最後の番号。量が多ければ途中までにするが、1 つは読む
async fn bodies_of(
    db: &impl ConnectionTrait,
    work: &Work,
    after: i64,
    rows: &[item::Model],
    bytes: usize,
) -> Result<(i64, HashMap<(i64, &'static str), item_body::Model>), Fault> {
    let first = rows.first().map_or(after, |row| row.seq);
    let until = rows.last().map_or(after, |row| row.seq);
    let bodies = |until: i64| {
        item_body::Entity::find()
            .filter(item_body::Column::SpaceId.eq(work.space.0))
            .filter(item_body::Column::Seq.gt(after))
            .filter(item_body::Column::Seq.lte(until))
            .filter(item_body::Column::Mode.is_in([work.mode.as_str(), work.target.as_str()]))
    };
    let sizes: Vec<(i64, i64)> = bodies(until)
        .select_only()
        .column(item_body::Column::Seq)
        .column_as(Expr::cust("CAST(SUM(LENGTH(body)) AS BIGINT)"), "size")
        .group_by(item_body::Column::Seq)
        .order_by_asc(item_body::Column::Seq)
        .into_tuple()
        .all(db)
        .await?;
    let mut size = 0;
    let end = sizes
        .into_iter()
        .find_map(|(seq, length)| {
            size += usize::try_from(length).unwrap_or(0);
            // 初めの 1 つは、大きくても読む
            (size > bytes && seq > first).then_some(seq - 1)
        })
        .unwrap_or(until);
    let read = bodies(end).all(db).await?;
    let mut bodies = HashMap::with_capacity(read.len());
    for body in read {
        bodies.insert((body.seq, parse_mode(&body.mode)?.as_str()), body);
    }
    Ok((end, bodies))
}

/// 写しの続きを書く権利を取る。ほかが先に進めたか、写しを作り直していれば `false`
async fn claim(
    txn: &impl ConnectionTrait,
    change: &space_change::Model,
) -> Result<bool, StoreError> {
    let claimed = space_change::Entity::update_many()
        .col_expr(space_change::Column::CopiedSeq, change.copied_seq.into())
        .filter(space_change::Column::SpaceId.eq(change.space_id))
        .filter(space_change::Column::Token.eq(change.token))
        .filter(space_change::Column::CopiedSeq.eq(change.copied_seq))
        .exec(txn)
        .await?;
    Ok(claimed.rows_affected > 0)
}
