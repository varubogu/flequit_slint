//! サーバへのログインとトークン
//!
//! アクセストークンはメモリだけに、リフレッシュトークンは資格情報ストアに置く。

use std::collections::HashMap;
use std::future::Future;
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use flequit_core::ports::server_sync::{
    ServerConnection, ServerLogin, ServerNotices, ServerSyncError,
};
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure_remote::{Client, Events, LoginAttempt, RemoteError, ServerUrl};
use flequit_model::types::id_types::DeviceId;
use flequit_sync::api::Tokens;
use flequit_sync::{ContentMode, KeyEpoch, KeyRing, SpaceId};
use flequit_types::errors::repository_error::RepositoryError;
use tokio::sync::Mutex;

/// 期限の少し前に取り直す
const EXPIRY_MARGIN: Duration = Duration::from_secs(30);

fn token_name(device_id: &DeviceId) -> String {
    format!("server-token-{device_id}")
}

fn store_error(error: String) -> ServerSyncError {
    RepositoryError::IOError(format!("could not use the credential store: {error}")).into()
}

pub(super) fn remote(error: RemoteError) -> ServerSyncError {
    match error {
        RemoteError::BadAddress(why) => ServerSyncError::BadAddress(why),
        RemoteError::Unreachable(why) => ServerSyncError::Unreachable(why),
        RemoteError::LoginRequired => ServerSyncError::LoginRequired,
        RemoteError::NotApproved => ServerSyncError::NotApproved,
        RemoteError::Refused { ref code, .. } => match code.as_str() {
            "GENERAL_003" => ServerSyncError::NotThere(error.to_string()),
            "SYNC_005" => ServerSyncError::ContentChanged,
            "SYNC_009" => ServerSyncError::Full,
            "SYNC_006" | "SYNC_007" => ServerSyncError::Outdated,
            _ => ServerSyncError::Refused(error.to_string()),
        },
        RemoteError::Unexpected(_) => ServerSyncError::Refused(error.to_string()),
    }
}

#[derive(Debug, Clone)]
struct AccessToken {
    token: String,
    expires_at: Instant,
}

/// ブラウザでのログインの途中
#[derive(Debug)]
pub struct RemoteLogin {
    attempt: LoginAttempt,
    connection: ServerConnection,
}

impl RemoteLogin {
    pub(super) fn content(&self) -> ContentMode {
        self.attempt.server_info().content
    }
}

impl ServerLogin for RemoteLogin {
    fn page(&self) -> &str {
        self.attempt.page()
    }

    fn hides_content(&self) -> bool {
        self.content() == ContentMode::Sealed
    }

    fn accept(&mut self, address: &str) -> bool {
        self.attempt.accept(address)
    }
}

/// 開いている更新の通知
#[derive(Debug)]
pub struct RemoteNotices(Events);

impl ServerNotices for RemoteNotices {
    async fn changed(&mut self) -> bool {
        self.0.changed().await
    }
}

/// 端末 ID ごとのアクセストークン
///
/// ロックは取り直す間も持つ。同じリフレッシュトークンを 2 度使うと、サーバは盗まれたとみなす。
#[derive(Debug, Default)]
pub(crate) struct ServerSessions {
    tokens: Mutex<HashMap<DeviceId, AccessToken>>,
    /// 開けた置き場の鍵。メモリにだけ置く
    pub(super) key_rings: KeyRings,
}

/// 置き場ごとの、開けた鍵。一覧の示す世代と照合値が同じ間だけ使える
#[derive(Debug, Default)]
pub(super) struct KeyRings(std::sync::Mutex<HashMap<SpaceId, KeyRing>>);

impl KeyRings {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SpaceId, KeyRing>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn get(&self, space: SpaceId, epoch: &KeyEpoch) -> Option<KeyRing> {
        let ring = self.lock().get(&space).cloned();
        ring.filter(|ring| ring.epoch() == *epoch)
    }

    pub(super) fn keep(&self, space: SpaceId, ring: &KeyRing) {
        self.lock().insert(space, ring.clone());
    }
}

impl ServerSessions {
    pub(super) async fn begin(
        url: &str,
        device_id: &DeviceId,
        device_name: &str,
        redirect: Option<&str>,
    ) -> Result<RemoteLogin, ServerSyncError> {
        let client = Client::new(ServerUrl::parse(url).map_err(remote)?);
        let connection = ServerConnection {
            url: client.server().as_str().to_string(),
            device_id: *device_id,
        };
        let attempt = LoginAttempt::start(client, device_id.0, device_name, redirect)
            .await
            .map_err(remote)?;
        Ok(RemoteLogin {
            attempt,
            connection,
        })
    }

    pub(super) async fn finish<S: SecretStore>(
        &self,
        login: RemoteLogin,
        store: &S,
    ) -> Result<ServerConnection, ServerSyncError> {
        let tokens = login.attempt.finish().await.map_err(remote)?;
        let mut sessions = self.tokens.lock().await;
        keep(&mut sessions, &login.connection.device_id, tokens, store)?;
        Ok(login.connection)
    }

    pub(super) async fn end<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let mut sessions = self.tokens.lock().await;
        sessions.remove(&connection.device_id);
        self.key_rings.lock().clear();
        let name = token_name(&connection.device_id);
        let token = read_token(store, &name)?;
        store.delete_secret(&name).map_err(store_error)?;
        if let Some(token) = token {
            let client = Client::new(ServerUrl::parse(&connection.url).map_err(remote)?);
            client.revoke(&token).await.map_err(remote)?;
        }
        Ok(())
    }

    async fn access_token<S: SecretStore>(
        &self,
        client: &Client,
        device_id: &DeviceId,
        rejected: Option<&str>,
        store: &S,
    ) -> Result<String, ServerSyncError> {
        let mut sessions = self.tokens.lock().await;
        if let Some(access) = sessions.get(device_id)
            && access.expires_at > Instant::now()
            && Some(access.token.as_str()) != rejected
        {
            return Ok(access.token.clone());
        }
        let refresh =
            read_token(store, &token_name(device_id))?.ok_or(ServerSyncError::LoginRequired)?;
        let tokens = client.refresh(&refresh).await.map_err(remote)?;
        keep(&mut sessions, device_id, tokens, store)
    }

    pub(super) async fn listen<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<RemoteNotices, ServerSyncError> {
        self.call(connection, store, |client, token| async move {
            client.events(&token).await
        })
        .await
        .map(RemoteNotices)
    }

    /// アクセストークンを付けて呼ぶ。拒まれたら 1 度だけ取り直す
    pub(super) async fn call<S, T, F, R>(
        &self,
        connection: &ServerConnection,
        store: &S,
        request: F,
    ) -> Result<T, ServerSyncError>
    where
        S: SecretStore,
        T: Send,
        F: Fn(Client, String) -> R + Send + Sync,
        R: Future<Output = Result<T, RemoteError>> + Send,
    {
        let client = Client::new(ServerUrl::parse(&connection.url).map_err(remote)?);
        let id = &connection.device_id;
        let token = self.access_token(&client, id, None, store).await?;
        match request(client.clone(), token.clone()).await {
            Err(RemoteError::LoginRequired) => {
                let token = self.access_token(&client, id, Some(&token), store).await?;
                request(client, token).await.map_err(remote)
            }
            other => other.map_err(remote),
        }
    }
}

fn read_token<S: SecretStore>(store: &S, name: &str) -> Result<Option<String>, ServerSyncError> {
    let bytes = store.read_secret(name).map_err(store_error)?;
    Ok(bytes.and_then(|bytes| String::from_utf8(bytes).ok()))
}

/// 新しいトークンを覚える。使い終えたリフレッシュトークンが残らないよう、先に資格情報ストアへ書く
fn keep<S: SecretStore>(
    sessions: &mut HashMap<DeviceId, AccessToken>,
    device_id: &DeviceId,
    tokens: Tokens,
    store: &S,
) -> Result<String, ServerSyncError> {
    store
        .write_secret(&token_name(device_id), tokens.refresh_token.as_bytes())
        .map_err(store_error)?;
    let lifetime = Duration::from_secs(tokens.expires_in).saturating_sub(EXPIRY_MARGIN);
    sessions.insert(
        *device_id,
        AccessToken {
            token: tokens.access_token.clone(),
            expires_at: Instant::now() + lifetime,
        },
    );
    Ok(tokens.access_token)
}
