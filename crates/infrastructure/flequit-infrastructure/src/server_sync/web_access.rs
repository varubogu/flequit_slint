//! [`WebAccessPort`] の実装

use async_trait::async_trait;
use chrono::DateTime;
use flequit_core::ports::server_sync::{ServerConnection, ServerSyncError};
use flequit_core::ports::signing::SecretStore;
use flequit_core::ports::web_access::{ServerSession, WaitingBrowser, WebAccessPort, WebKey};
use uuid::Uuid;

use super::invalid;
use crate::infrastructure_repositories::InfrastructureRepositories;

fn parse_id(id: &str) -> Result<Uuid, ServerSyncError> {
    Ok(Uuid::parse_str(id).map_err(|e| invalid(e.to_string()))?)
}

#[async_trait]
impl WebAccessPort for InfrastructureRepositories {
    async fn web_key<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Option<WebKey>, ServerSyncError> {
        let access = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.web_access(&token).await
            })
            .await?;
        let is_web_only = access.is_web_only;
        Ok(access.key.map(|key| WebKey {
            public_key: key.public_key,
            is_approved: key.is_approved,
            is_web_only,
        }))
    }

    async fn make_web_key<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<WebKey, ServerSyncError> {
        let key = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.make_web_key(&token).await
            })
            .await?;
        Ok(WebKey {
            public_key: key.public_key,
            is_approved: key.is_approved,
            // 頼んでいるのがアプリ
            is_web_only: false,
        })
    }

    async fn waiting_browsers<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Vec<WaitingBrowser>, ServerSyncError> {
        let waiting = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.waiting_browsers(&token).await
            })
            .await?;
        let browsers = waiting.browsers.into_iter().map(|browser| WaitingBrowser {
            id: browser.id.to_string(),
            name: browser.name,
            confirmation_code: browser.confirmation_code,
        });
        Ok(browsers.collect())
    }

    async fn approve_browser<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        confirmation_code: &str,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let id = parse_id(id)?;
        self.server_sessions
            .call(connection, store, |client, token| {
                let code = confirmation_code.to_string();
                async move { client.approve_browser(&token, id, code).await }
            })
            .await
    }

    async fn server_sessions<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Vec<ServerSession>, ServerSyncError> {
        let logins = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.sessions(&token).await
            })
            .await?;
        let sessions = logins.sessions.into_iter().map(|login| ServerSession {
            id: login.id.to_string(),
            name: login.device_name,
            is_browser: login.is_browser,
            last_used_at: DateTime::from_timestamp_millis(login.last_used_at),
            is_current: login.is_current,
        });
        Ok(sessions.collect())
    }

    async fn end_server_session<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let id = parse_id(id)?;
        self.server_sessions
            .call(connection, store, |client, token| async move {
                client.end_session(&token, id).await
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
    impl WebAccessPort for MockInfrastructureRepositories {
        async fn web_key<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<Option<WebKey>, ServerSyncError> {
            offline()
        }

        async fn make_web_key<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<WebKey, ServerSyncError> {
            offline()
        }

        async fn waiting_browsers<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<Vec<WaitingBrowser>, ServerSyncError> {
            offline()
        }

        async fn approve_browser<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &str,
            _: &str,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn server_sessions<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<Vec<ServerSession>, ServerSyncError> {
            offline()
        }

        async fn end_server_session<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &str,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }
    }
}
