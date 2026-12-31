//! 予定表の配信の設定
//!
//! 秘密の URL のトークンはハッシュだけを置き、名前と条件は保存時の鍵で暗号化する。
//!
//! 設計: `docs/ja/develop/design/data/calendar-delivery.md`

use std::time::Duration;

use flequit_infrastructure_automerge::signatures::KeyId;
use flequit_model::types::id_types::UserId;
use flequit_query::datetime::DisplayTimezone;
use flequit_sync::api::{CalendarFeedSettings, MAX_CALENDAR_FEEDS};
use flequit_sync::{ContentMode, Principal};
use sea_orm::sea_query::ExprTrait;
use sea_orm::{
    ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set, TransactionTrait,
};
use uuid::Uuid;

use super::accounts::millis;
use super::entities::{calendar_feed, space};
use super::principals::lock_principal;
use super::{Store, StoreError, fixed, now_ms};
use crate::secret::{random_token, token_hash};

const MAX_NAME_CHARS: usize = 200;
const MAX_QUERY_BYTES: usize = 8 * 1024;

/// 取りに来た日時を書き直す間隔。頻繁に取りに来られても、書き込みは増やさない
const FETCH_RECORD_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CalendarFeedRecord {
    pub id: Uuid,
    /// 作った②。この人が今読めるものだけを配る
    pub owner: Principal,
    pub settings: CalendarFeedSettings,
    pub created_at: i64,
    pub last_fetched_at: Option<i64>,
}

impl Store {
    /// 作った順
    pub async fn calendar_feeds(
        &self,
        owner: &Principal,
    ) -> Result<Vec<CalendarFeedRecord>, StoreError> {
        calendar_feed::Entity::find()
            .filter(calendar_feed::Column::UserId.eq(owner.user.0))
            .filter(calendar_feed::Column::Root.eq(owner.root.0.to_vec()))
            .order_by_asc(calendar_feed::Column::CreatedAt)
            .order_by_asc(calendar_feed::Column::Id)
            .all(&self.db)
            .await?
            .iter()
            .map(|row| self.calendar_record(row))
            .collect()
    }

    /// 配信を作り、ID と URL のトークンを返す
    pub async fn create_calendar_feed(
        &self,
        owner: &Principal,
        settings: &CalendarFeedSettings,
    ) -> Result<(Uuid, String), StoreError> {
        check(settings)?;
        if self.content().await?.content == ContentMode::Sealed {
            return Err(StoreError::OtherMode);
        }
        let id = Uuid::new_v4();
        let token = random_token();
        let txn = self.db.begin().await?;
        if !lock_principal(&txn, owner).await? {
            return Err(StoreError::NotAllowed(
                "a key list comes before the first calendar",
            ));
        }
        let made = calendar_feed::Entity::find()
            .filter(calendar_feed::Column::UserId.eq(owner.user.0))
            .filter(calendar_feed::Column::Root.eq(owner.root.0.to_vec()))
            .count(&txn)
            .await?;
        if made >= MAX_CALENDAR_FEEDS as u64 {
            return Err(StoreError::NotAllowed("too many calendars"));
        }
        calendar_feed::Entity::insert(calendar_feed::ActiveModel {
            id: Set(id),
            token_hash: Set(token_hash(&token)),
            user_id: Set(owner.user.0),
            root: Set(owner.root.0.to_vec()),
            settings: Set(self.encrypt_settings(id, settings)?),
            created_at: Set(now_ms()),
            last_fetched_at: Set(None),
        })
        .exec_without_returning(&txn)
        .await?;
        txn.commit().await?;
        Ok((id, token))
    }

    pub async fn change_calendar_feed(
        &self,
        owner: &Principal,
        id: Uuid,
        settings: &CalendarFeedSettings,
    ) -> Result<(), StoreError> {
        check(settings)?;
        let changed = calendar_feed::Entity::update_many()
            .col_expr(
                calendar_feed::Column::Settings,
                self.encrypt_settings(id, settings)?.into(),
            )
            .filter(calendar_feed::Column::Id.eq(id))
            .filter(calendar_feed::Column::UserId.eq(owner.user.0))
            .filter(calendar_feed::Column::Root.eq(owner.root.0.to_vec()))
            .exec(&self.db)
            .await?;
        found(changed.rows_affected)
    }

    /// URL を作り直し、新しいトークンを返す。前の URL はすぐ使えなくなる
    pub async fn rotate_calendar_feed(
        &self,
        owner: &Principal,
        id: Uuid,
    ) -> Result<String, StoreError> {
        let token = random_token();
        let changed = calendar_feed::Entity::update_many()
            .col_expr(calendar_feed::Column::TokenHash, token_hash(&token).into())
            .filter(calendar_feed::Column::Id.eq(id))
            .filter(calendar_feed::Column::UserId.eq(owner.user.0))
            .filter(calendar_feed::Column::Root.eq(owner.root.0.to_vec()))
            .exec(&self.db)
            .await?;
        found(changed.rows_affected)?;
        Ok(token)
    }

    pub async fn delete_calendar_feed(
        &self,
        owner: &Principal,
        id: Uuid,
    ) -> Result<(), StoreError> {
        let deleted = calendar_feed::Entity::delete_many()
            .filter(calendar_feed::Column::Id.eq(id))
            .filter(calendar_feed::Column::UserId.eq(owner.user.0))
            .filter(calendar_feed::Column::Root.eq(owner.root.0.to_vec()))
            .exec(&self.db)
            .await?;
        found(deleted.rows_affected)
    }

    /// URL のトークンの配信
    pub async fn calendar_feed_at(&self, token: &str) -> Result<CalendarFeedRecord, StoreError> {
        let row = calendar_feed::Entity::find()
            .filter(calendar_feed::Column::TokenHash.eq(token_hash(token)))
            .one(&self.db)
            .await?
            .ok_or(StoreError::NotFound)?;
        self.calendar_record(&row)
    }

    /// 今取りに来たことを残す
    pub async fn note_calendar_fetch(&self, id: Uuid) -> Result<(), StoreError> {
        let now = now_ms();
        calendar_feed::Entity::update_many()
            .col_expr(calendar_feed::Column::LastFetchedAt, Some(now).into())
            .filter(calendar_feed::Column::Id.eq(id))
            .filter(
                calendar_feed::Column::LastFetchedAt
                    .is_null()
                    .or(calendar_feed::Column::LastFetchedAt
                        .lt(now - millis(FETCH_RECORD_INTERVAL))),
            )
            .exec(&self.db)
            .await?;
        Ok(())
    }

    pub(super) async fn count_calendar_feeds(&self) -> Result<u64, StoreError> {
        Ok(calendar_feed::Entity::find().count(&self.db).await?)
    }

    /// サーバが読める置き場がもう無ければ、配信の設定を消す
    pub(super) async fn forget_stopped_calendars(&self) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        let readable = space::Entity::find()
            .filter(space::Column::AccessSeq.is_not_null())
            .filter(space::Column::Mode.eq(ContentMode::Readable.as_str()))
            .count(&txn)
            .await?;
        if readable == 0 {
            calendar_feed::Entity::delete_many().exec(&txn).await?;
        }
        txn.commit().await?;
        Ok(())
    }

    fn encrypt_settings(
        &self,
        id: Uuid,
        settings: &CalendarFeedSettings,
    ) -> Result<Vec<u8>, StoreError> {
        let json = serde_json::to_vec(settings).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        self.key.encrypt(&settings_context(id), &json)
    }

    fn calendar_record(
        &self,
        row: &calendar_feed::Model,
    ) -> Result<CalendarFeedRecord, StoreError> {
        let json = self.key.decrypt(&settings_context(row.id), &row.settings)?;
        Ok(CalendarFeedRecord {
            id: row.id,
            owner: Principal {
                user: UserId(row.user_id),
                root: KeyId(fixed(&row.root)?),
            },
            settings: serde_json::from_slice(&json)
                .map_err(|e| StoreError::Corrupt(format!("calendar: {e}")))?,
            created_at: row.created_at,
            last_fetched_at: row.last_fetched_at,
        })
    }
}

fn settings_context(id: Uuid) -> Vec<u8> {
    let mut context = b"flequit/calendar-feed/v1\0".to_vec();
    context.extend_from_slice(id.as_bytes());
    context
}

fn found(rows: u64) -> Result<(), StoreError> {
    if rows == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

fn check(settings: &CalendarFeedSettings) -> Result<(), StoreError> {
    let invalid = |what: &str| Err(StoreError::Invalid(what.into()));
    if settings.name.trim().is_empty() || settings.name.chars().count() > MAX_NAME_CHARS {
        return invalid("the name is empty or too long");
    }
    if settings.query.len() > MAX_QUERY_BYTES {
        return invalid("the query is too long");
    }
    // 知らない名前をサーバの場所の時刻で読むと、日付のずれた予定を配ってしまう
    if DisplayTimezone::named(&settings.timezone).is_none() {
        return invalid("the timezone is unknown");
    }
    Ok(())
}
