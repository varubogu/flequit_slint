//! 中身の方式の変更: サーバ全体の状態と、運営者の命令
//!
//! 設定ファイルの方式を「目標」として受け取り、置き場は 1 つずつ変える（`conversion.rs`）。`content` は新しく作る
//! 置き場の方式で、切り替えの命令で目標に変わる。その後は、残った置き場も用意ができ次第切り替わる。
//!
//! 設計: `docs/ja/develop/design/data/server-content-modes.md`「切り替えの流れ」

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use flequit_sync::{ContentMode, Principal, ReceiveSecret, SpaceId};
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
    TransactionTrait,
};
use serde::Serialize;
use uuid::Uuid;

use super::conversion::{ConversionLimits, Stage, SwitchReport, delete_bodies, is_current};
use super::entities::{content_state, server_secret, space, space_change};
use super::notices::Topic;
use super::principals::key_list;
use super::spaces::current_access;
use super::web::has_devices;
use super::{Store, StoreError, fixed, lock_space, now_ms};

const ROW: i32 = 1;

/// 所有者から変換に要る鍵を受け取るための、サーバの受け取り鍵。使い終えたら消し、次は新しく作る
const KEY_NAME: &str = "content_change_key";
const KEY_CONTEXT: &[u8] = b"flequit/content-change-key/v1";

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ContentState {
    /// 新しく作る置き場の方式
    pub content: ContentMode,
    /// 変えようとしている先の方式。変えていなければ `content` と同じ
    pub target: ContentMode,
    pub is_paused: bool,
    /// 変換を始められない理由
    pub problem: Option<String>,
}

/// 置き場がまだ切り替えられない理由
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingReason {
    /// 所有者の端末がまだ準備をしていない（`readable` にするときは、同意も要る）
    WaitingForOwner,
    /// 所有者がブラウザだけを使っていて、準備のできる端末が無い
    OwnerHasNoDevice,
    /// 写しているか、確かめている
    Converting,
    /// 端末が鍵を開けて確かめるのを待っている
    WaitingForDevice,
    /// 元の荷が壊れていて変換できない
    SourceDamaged,
    /// 作り直しても、写しが元と違った
    CopyDiffers,
}

impl WaitingReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WaitingForOwner => "waiting for a device of the owner to prepare it",
            Self::OwnerHasNoDevice => {
                "waiting for the owner, who uses only browsers, to start using the app"
            }
            Self::Converting => "still converting",
            Self::WaitingForDevice => "waiting for a device to confirm that it can open the copy",
            Self::SourceDamaged => "the stored items are damaged",
            Self::CopyDiffers => "the copy differs from the stored items",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct Unfinished {
    pub space: SpaceId,
    pub reason: WaitingReason,
}

/// `content status` の内容
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct ContentStatus {
    pub content: ContentMode,
    pub target: ContentMode,
    pub is_paused: bool,
    pub problem: Option<String>,
    pub spaces: u64,
    /// すでに目標の方式の置き場
    pub done: u64,
    /// 切り替えられる置き場
    pub ready: u64,
    pub unfinished: Vec<Unfinished>,
    /// まだ写していない荷の数
    pub items_behind: u64,
    /// 古い方式の本体が残っている置き場
    pub kept_copies: u64,
    /// 予定表の配信。`sealed` へ切り替えると止まる
    pub calendar_feeds: u64,
}

impl ContentStatus {
    /// 切り替えの命令を、残す置き場なしに受け付けられるか
    pub fn is_ready(&self) -> bool {
        self.ready > 0 && self.unfinished.is_empty()
    }

    pub fn reasons(&self) -> BTreeMap<WaitingReason, usize> {
        let mut counts = BTreeMap::new();
        for unfinished in &self.unfinished {
            *counts.entry(unfinished.reason).or_default() += 1;
        }
        counts
    }
}

/// 置き場の所有者に、準備のできる端末があるか
async fn owner_has_device(
    db: &impl ConnectionTrait,
    row: &space::Model,
    known: &mut HashMap<Principal, bool>,
) -> Result<bool, StoreError> {
    let Some(list) = current_access(db, row).await? else {
        return Ok(true);
    };
    let owner = list.access.owner;
    if let Some(has_device) = known.get(&owner) {
        return Ok(*has_device);
    }
    let has_device = has_devices(&key_list(db, &owner).await?);
    known.insert(owner, has_device);
    Ok(has_device)
}

/// 後片付けの結果
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Finalized {
    pub cleaned: u64,
    /// 保管期間が過ぎていないので残した
    pub kept: u64,
}

pub(super) fn parse_mode(value: &str) -> Result<ContentMode, StoreError> {
    ContentMode::parse(value).ok_or_else(|| StoreError::Corrupt("unknown content mode".into()))
}

impl Store {
    pub async fn content(&self) -> Result<ContentState, StoreError> {
        if let Some(row) = content_state::Entity::find_by_id(ROW).one(&self.db).await? {
            return state(&row);
        }
        let content = self.used_mode().await?.unwrap_or(ContentMode::Readable);
        Ok(ContentState {
            content,
            target: content,
            is_paused: false,
            problem: None,
        })
    }

    async fn used_mode(&self) -> Result<Option<ContentMode>, StoreError> {
        space::Entity::find()
            .order_by_asc(space::Column::CreatedAt)
            .one(&self.db)
            .await?
            .map(|row| parse_mode(&row.mode))
            .transpose()
    }

    /// 設定ファイルの方式を目標にする。今の方式に戻したときは、変換をやめて写しと預かった鍵を消す
    ///
    /// 置き場がまだ無ければ、変換も命令も要らないので、すぐその方式になる。
    pub async fn set_content_target(&self, target: ContentMode) -> Result<(), StoreError> {
        let used = self.used_mode().await?;
        content_state::Entity::insert(content_state::ActiveModel {
            id: Set(ROW),
            content: Set(used.unwrap_or(target).as_str().into()),
            target: Set(target.as_str().into()),
            is_paused: Set(false),
            worker: Set(None),
            worker_until: Set(0),
            problem: Set(None),
        })
        .on_conflict_do_nothing_on([content_state::Column::Id])
        .exec_without_returning(&self.db)
        .await?;
        let before = self.content().await?.target;
        let mut change = content_state::Entity::update_many()
            .col_expr(content_state::Column::Target, target.as_str().into())
            .col_expr(content_state::Column::Problem, Expr::value(None::<String>))
            .filter(content_state::Column::Id.eq(ROW));
        if used.is_none() {
            change = change.col_expr(content_state::Column::Content, target.as_str().into());
        }
        change.exec(&self.db).await?;
        if used.is_none() && before != target {
            self.forget_web_keys().await?;
        }
        if before != target {
            // 端末に準備をしてもらう
            self.announce(Topic::Everyone).await?;
        }
        self.drop_stale_changes(target).await
    }

    /// 目標でなくなった方式への変換をやめる
    pub(super) async fn drop_stale_changes(&self, target: ContentMode) -> Result<(), StoreError> {
        let stale = space_change::Entity::find()
            .filter(space_change::Column::Target.ne(target.as_str()))
            .filter(space_change::Column::Stage.is_in(Stage::UNDER_WAY.map(Stage::as_str)))
            .all(&self.db)
            .await?;
        for row in stale {
            let txn = self.db.begin().await?;
            let space = match lock_space(&txn, SpaceId(row.space_id)).await {
                Err(StoreError::NotFound) => continue,
                other => other?,
            };
            let change = space_change::Entity::find_by_id(row.space_id)
                .one(&txn)
                .await?;
            if change.is_none_or(|change| change.token != row.token) {
                continue;
            }
            delete_bodies(&txn, SpaceId(row.space_id), &row.target).await?;
            if space.mode == ContentMode::Sealed.as_str() {
                // サーバは鍵を知ってしまった。所有者が新しい世代に替えるまで覚えておく
                space_change::Entity::update_many()
                    .col_expr(space_change::Column::Stage, Stage::Canceled.as_str().into())
                    .col_expr(space_change::Column::Preparation, "".into())
                    .filter(space_change::Column::SpaceId.eq(row.space_id))
                    .exec(&txn)
                    .await?;
            } else {
                space_change::Entity::delete_by_id(row.space_id)
                    .exec(&txn)
                    .await?;
            }
            self.commit(txn, [Topic::Space(SpaceId(row.space_id))])
                .await?;
        }
        self.forget_unused_key().await
    }

    pub async fn pause_content_change(&self, is_paused: bool) -> Result<(), StoreError> {
        content_state::Entity::update_many()
            .col_expr(content_state::Column::IsPaused, is_paused.into())
            .filter(content_state::Column::Id.eq(ROW))
            .exec(&self.db)
            .await?;
        if !is_paused {
            // 止まった置き場も、写しを初めから作り直してもう一度試す
            space_change::Entity::update_many()
                .col_expr(space_change::Column::Stage, Stage::Copying.as_str().into())
                .col_expr(space_change::Column::Token, Uuid::new_v4().into())
                .col_expr(space_change::Column::CopiedSeq, 0.into())
                .col_expr(space_change::Column::VerifiedSeq, 0.into())
                .col_expr(space_change::Column::HasFailed, false.into())
                .col_expr(space_change::Column::Problem, Expr::value(None::<String>))
                .filter(space_change::Column::Stage.eq(Stage::Stopped.as_str()))
                .exec(&self.db)
                .await?;
        }
        Ok(())
    }

    pub async fn content_status(&self) -> Result<ContentStatus, StoreError> {
        let state = self.content().await?;
        let mut status = ContentStatus {
            content: state.content,
            target: state.target,
            is_paused: state.is_paused,
            problem: state.problem,
            spaces: 0,
            done: 0,
            ready: 0,
            unfinished: Vec::new(),
            items_behind: 0,
            kept_copies: space_change::Entity::find()
                .filter(space_change::Column::Stage.eq(Stage::Switched.as_str()))
                .count(&self.db)
                .await?,
            calendar_feeds: self.count_calendar_feeds().await?,
        };
        // 一覧の届いていない置き場は、だれも読めず、中身も無い
        let spaces = space::Entity::find()
            .filter(space::Column::AccessSeq.is_not_null())
            .order_by_asc(space::Column::Id)
            .all(&self.db)
            .await?;
        let mut owners = HashMap::new();
        for row in spaces {
            status.spaces += 1;
            if row.mode == state.target.as_str() {
                status.done += 1;
                continue;
            }
            let change = space_change::Entity::find_by_id(row.id)
                .one(&self.db)
                .await?;
            let copied = change.as_ref().map_or(0, |change| change.copied_seq);
            status.items_behind += u64::try_from(row.last_seq - copied).unwrap_or(0);
            let change = match change {
                Some(change)
                    if is_current(&self.db, &row, &change, state.target, &mut HashMap::new())
                        .await? =>
                {
                    Some(change)
                }
                _ => None,
            };
            let reason = match change.as_ref().map(Stage::of).transpose()? {
                None => match owner_has_device(&self.db, &row, &mut owners).await? {
                    true => WaitingReason::WaitingForOwner,
                    false => WaitingReason::OwnerHasNoDevice,
                },
                Some(Stage::Ready) => {
                    status.ready += 1;
                    continue;
                }
                Some(Stage::Verified) => WaitingReason::WaitingForDevice,
                Some(Stage::Stopped) => match change.and_then(|change| change.problem).as_deref() {
                    Some(SOURCE_DAMAGED) => WaitingReason::SourceDamaged,
                    _ => WaitingReason::CopyDiffers,
                },
                Some(_) => WaitingReason::Converting,
            };
            status.unfinished.push(Unfinished {
                space: SpaceId(row.id),
                reason,
            });
        }
        Ok(status)
    }

    /// 切り替える。`leave_unfinished` でなければ、用意のできていない置き場が 1 つでもあると何もしない
    ///
    /// 途中で落ちても、もう一度呼ぶか、変換を進めるサーバが続きを行う。
    pub async fn switch_content(
        &self,
        leave_unfinished: bool,
        limits: &ConversionLimits,
    ) -> Result<SwitchReport, StoreError> {
        let status = self.content_status().await?;
        if status.content == status.target && status.done == status.spaces {
            return Ok(SwitchReport::default());
        }
        if !leave_unfinished && !status.unfinished.is_empty() {
            let reasons: Vec<String> = status
                .reasons()
                .iter()
                .map(|(reason, count)| format!("{count}: {}", reason.as_str()))
                .collect();
            return Err(StoreError::NotReady(format!(
                "{} of {} spaces cannot switch yet ({})",
                status.unfinished.len(),
                status.spaces,
                reasons.join("; ")
            )));
        }
        // 先に変える。途中で落ちても残りは自動で切り替わり、古い方式の置き場はもう増えない
        content_state::Entity::update_many()
            .col_expr(
                content_state::Column::Content,
                status.target.as_str().into(),
            )
            .filter(content_state::Column::Id.eq(ROW))
            .filter(content_state::Column::Target.eq(status.target.as_str()))
            .exec(&self.db)
            .await?;
        self.forget_web_keys().await?;
        self.switch_ready(status.target, limits).await
    }

    /// 切り替えてから `retention` を過ぎた置き場の、古い方式の本体と、変換用の鍵を消す
    pub async fn finalize_content(&self, retention: Duration) -> Result<Finalized, StoreError> {
        let retention = i64::try_from(retention.as_millis()).unwrap_or(i64::MAX);
        let before = now_ms().saturating_sub(retention);
        let mut result = Finalized {
            cleaned: 0,
            kept: 0,
        };
        let switched = space_change::Entity::find()
            .filter(space_change::Column::Stage.eq(Stage::Switched.as_str()))
            .all(&self.db)
            .await?;
        for row in switched {
            if row.switched_at.is_none_or(|at| at > before) {
                result.kept += 1;
                continue;
            }
            let space = SpaceId(row.space_id);
            let txn = self.db.begin().await?;
            let current = match lock_space(&txn, space).await {
                Err(StoreError::NotFound) => continue,
                other => other?,
            };
            let deleted = space_change::Entity::delete_many()
                .filter(space_change::Column::SpaceId.eq(row.space_id))
                .filter(space_change::Column::Token.eq(row.token))
                .filter(space_change::Column::Stage.eq(Stage::Switched.as_str()))
                .exec(&txn)
                .await?;
            if deleted.rows_affected == 0 {
                continue;
            }
            let old = match parse_mode(&current.mode)? {
                ContentMode::Readable => {
                    super::space_keys::delete_keys(&txn, space).await?;
                    ContentMode::Sealed
                }
                ContentMode::Sealed => ContentMode::Readable,
            };
            delete_bodies(&txn, space, old.as_str()).await?;
            txn.commit().await?;
            result.cleaned += 1;
        }
        self.forget_unused_key().await?;
        let state = self.content().await?;
        if result.kept == 0
            && state.content == ContentMode::Sealed
            && state.target == ContentMode::Sealed
        {
            self.forget_stopped_calendars().await?;
        }
        Ok(result)
    }

    /// 変換を進める担当になる（か、期限を延ばす）。ほかのサーバが進めていれば `None`
    pub(super) async fn lease(&self, worker: Uuid) -> Result<Option<ContentState>, StoreError> {
        const LEASE_MS: i64 = 60_000;

        let now = now_ms();
        let taken = content_state::Entity::update_many()
            .col_expr(content_state::Column::Worker, Expr::value(Some(worker)))
            .col_expr(content_state::Column::WorkerUntil, (now + LEASE_MS).into())
            .filter(content_state::Column::Id.eq(ROW))
            .filter(
                content_state::Column::Worker
                    .eq(worker)
                    .or(content_state::Column::WorkerUntil.lt(now)),
            )
            .exec(&self.db)
            .await?;
        if taken.rows_affected == 0 {
            return Ok(None);
        }
        self.content().await.map(Some)
    }

    /// 前の担当の期限を待たずに引き継ぐ。前の担当が止まっていると分かっているときに使う
    pub async fn take_over(&self, worker: Uuid) -> Result<(), StoreError> {
        content_state::Entity::update_many()
            .col_expr(content_state::Column::Worker, Expr::value(Some(worker)))
            .col_expr(content_state::Column::WorkerUntil, 0.into())
            .filter(content_state::Column::Id.eq(ROW))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    pub(super) async fn set_content_problem(
        &self,
        problem: Option<&str>,
    ) -> Result<(), StoreError> {
        content_state::Entity::update_many()
            .col_expr(
                content_state::Column::Problem,
                Expr::value(problem.map(str::to_string)),
            )
            .filter(content_state::Column::Id.eq(ROW))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    /// サーバの受け取り鍵。無ければ作る
    pub(super) async fn conversion_secret(&self) -> Result<ReceiveSecret, StoreError> {
        let made = ReceiveSecret::generate();
        server_secret::Entity::insert(server_secret::ActiveModel {
            name: Set(KEY_NAME.into()),
            value: Set(self.key.encrypt(KEY_CONTEXT, made.as_bytes())?),
        })
        .on_conflict_do_nothing_on([server_secret::Column::Name])
        .exec_without_returning(&self.db)
        .await?;
        self.stored_conversion_secret(&self.db)
            .await?
            .ok_or_else(|| StoreError::Corrupt("the conversion key is missing".into()))
    }

    pub(super) async fn stored_conversion_secret(
        &self,
        db: &impl ConnectionTrait,
    ) -> Result<Option<ReceiveSecret>, StoreError> {
        let Some(row) = server_secret::Entity::find_by_id(KEY_NAME.to_string())
            .one(db)
            .await?
        else {
            return Ok(None);
        };
        let bytes = self.key.decrypt(KEY_CONTEXT, &row.value)?;
        Ok(Some(ReceiveSecret::from_bytes(fixed(&bytes)?)))
    }

    /// 預かった鍵がもう無ければ、それを開ける鍵も消す
    async fn forget_unused_key(&self) -> Result<(), StoreError> {
        let kept = space_change::Entity::find()
            .filter(space_change::Column::Preparation.ne(""))
            .count(&self.db)
            .await?;
        if kept == 0 {
            server_secret::Entity::delete_by_id(KEY_NAME.to_string())
                .exec(&self.db)
                .await?;
        }
        Ok(())
    }
}

/// [`space_change::Model::problem`] の値
pub(super) const SOURCE_DAMAGED: &str = "source_damaged";
pub(super) const COPY_DIFFERS: &str = "copy_differs";

fn state(row: &content_state::Model) -> Result<ContentState, StoreError> {
    Ok(ContentState {
        content: parse_mode(&row.content)?,
        target: parse_mode(&row.target)?,
        is_paused: row.is_paused,
        problem: row.problem.clone(),
    })
}
