//! 同期サーバによる予定表の配信の管理。配信の設定はサーバだけにあり、端末は覚えない
//!
//! 設計: `docs/ja/develop/design/data/calendar-delivery.md`

use flequit_types::errors::service_error::ServiceError;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::server_calendar::{ServerCalendar, ServerCalendarSettings};
use crate::ports::server_sync::ServerSyncError;
use crate::ports::signing::SecretStore;
use crate::services::server_sync_service::require_server;

/// 今あるものを作った順に返す
pub async fn calendars<R>(
    repositories: &R,
    store: &impl SecretStore,
) -> Result<Vec<ServerCalendar>, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    repositories
        .server_calendars(&identity.connection, store)
        .await
}

/// 配信を作り、その URL を返す。URL は後から見られない
pub async fn create<R>(
    repositories: &R,
    store: &impl SecretStore,
    settings: &ServerCalendarSettings,
) -> Result<String, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    if settings.name.trim().is_empty() {
        return Err(ServiceError::ValidationError("The calendar has no name".into()).into());
    }
    let (identity, _) = require_server(repositories).await?;
    repositories
        .create_server_calendar(&identity.connection, settings, store)
        .await
}

/// 配信の条件を `query` に、タイムゾーンを `timezone` に変える。URL は変わらない
pub async fn use_query<R>(
    repositories: &R,
    store: &impl SecretStore,
    id: &str,
    query: String,
    timezone: String,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    let connection = &identity.connection;
    let calendar = repositories
        .server_calendars(connection, store)
        .await?
        .into_iter()
        .find(|calendar| calendar.id == id)
        .ok_or_else(|| ServerSyncError::NotThere("the calendar".into()))?;
    let settings = ServerCalendarSettings {
        name: calendar.settings.name,
        query,
        timezone,
    };
    repositories
        .change_server_calendar(connection, id, &settings, store)
        .await
}

/// URL を作り直して返す。前の URL は使えなくなる
pub async fn rotate<R>(
    repositories: &R,
    store: &impl SecretStore,
    id: &str,
) -> Result<String, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    repositories
        .rotate_server_calendar(&identity.connection, id, store)
        .await
}

pub async fn delete<R>(
    repositories: &R,
    store: &impl SecretStore,
    id: &str,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    repositories
        .delete_server_calendar(&identity.connection, id, store)
        .await
}
