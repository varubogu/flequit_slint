//! [`ServerCalendarPort`] の実装

use async_trait::async_trait;
use chrono::DateTime;
use flequit_core::ports::server_calendar::{
    MAX_SERVER_CALENDARS, ServerCalendar, ServerCalendarPort, ServerCalendarProblem,
    ServerCalendarSettings,
};
use flequit_core::ports::server_sync::{ServerConnection, ServerSyncError};
use flequit_core::ports::signing::SecretStore;
use flequit_sync::api::{
    CalendarFeed, CalendarFeedProblem, CalendarFeedSettings, MAX_CALENDAR_FEEDS,
};
use uuid::Uuid;

use super::invalid;
use crate::infrastructure_repositories::InfrastructureRepositories;

const _: () = assert!(MAX_SERVER_CALENDARS == MAX_CALENDAR_FEEDS);

fn to_calendar(feed: CalendarFeed) -> ServerCalendar {
    ServerCalendar {
        id: feed.id.to_string(),
        settings: ServerCalendarSettings {
            name: feed.settings.name,
            query: feed.settings.query,
            timezone: feed.settings.timezone,
        },
        last_fetched_at: feed
            .last_fetched_at
            .and_then(DateTime::from_timestamp_millis),
        problem: feed.problem.map(|problem| match problem {
            CalendarFeedProblem::Condition => ServerCalendarProblem::Condition,
            CalendarFeedProblem::NotReady => ServerCalendarProblem::NotReady,
            CalendarFeedProblem::NoProjects => ServerCalendarProblem::NoProjects,
            CalendarFeedProblem::Sealed => ServerCalendarProblem::Sealed,
            CalendarFeedProblem::Incomplete => ServerCalendarProblem::Incomplete,
            CalendarFeedProblem::Unknown => ServerCalendarProblem::Unknown,
        }),
    }
}

fn to_settings(settings: &ServerCalendarSettings) -> CalendarFeedSettings {
    CalendarFeedSettings {
        name: settings.name.clone(),
        query: settings.query.clone(),
        timezone: settings.timezone.clone(),
    }
}

fn parse_id(id: &str) -> Result<Uuid, ServerSyncError> {
    Ok(Uuid::parse_str(id).map_err(|e| invalid(e.to_string()))?)
}

#[async_trait]
impl ServerCalendarPort for InfrastructureRepositories {
    async fn server_calendars<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Vec<ServerCalendar>, ServerSyncError> {
        let calendars = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.calendar_feeds(&token).await
            })
            .await?;
        Ok(calendars.feeds.into_iter().map(to_calendar).collect())
    }

    async fn create_server_calendar<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        settings: &ServerCalendarSettings,
        store: &S,
    ) -> Result<String, ServerSyncError> {
        let made = self
            .server_sessions
            .call(connection, store, |client, token| {
                let settings = to_settings(settings);
                async move { client.create_calendar_feed(&token, settings).await }
            })
            .await?;
        Ok(made.url)
    }

    async fn change_server_calendar<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        settings: &ServerCalendarSettings,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let id = parse_id(id)?;
        self.server_sessions
            .call(connection, store, |client, token| {
                let settings = to_settings(settings);
                async move { client.change_calendar_feed(&token, id, settings).await }
            })
            .await
    }

    async fn rotate_server_calendar<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        store: &S,
    ) -> Result<String, ServerSyncError> {
        let id = parse_id(id)?;
        let made = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.rotate_calendar_feed(&token, id).await
            })
            .await?;
        Ok(made.url)
    }

    async fn delete_server_calendar<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let id = parse_id(id)?;
        self.server_sessions
            .call(connection, store, |client, token| async move {
                client.delete_calendar_feed(&token, id).await
            })
            .await
    }
}

/// テスト用: サーバへつながらない
#[cfg(test)]
mod mock {
    use super::*;
    use crate::infrastructure_repositories::mock::MockInfrastructureRepositories;
    use crate::server_sync::mock::offline;

    #[async_trait]
    impl ServerCalendarPort for MockInfrastructureRepositories {
        async fn server_calendars<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<Vec<ServerCalendar>, ServerSyncError> {
            offline()
        }

        async fn create_server_calendar<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &ServerCalendarSettings,
            _: &S,
        ) -> Result<String, ServerSyncError> {
            offline()
        }

        async fn change_server_calendar<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &str,
            _: &ServerCalendarSettings,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn rotate_server_calendar<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &str,
            _: &S,
        ) -> Result<String, ServerSyncError> {
            offline()
        }

        async fn delete_server_calendar<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &str,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }
    }
}
