//! 「Web で使う」の管理
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「ログインと承認」「サーバに委ねる鍵」

use std::collections::HashSet;

use flequit_types::errors::service_error::ServiceError;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::server_sync::ServerSyncError;
use crate::ports::signing::SecretStore;
use crate::ports::web_access::{ServerSession, WaitingBrowser};
use crate::services::folder_sync_service::save_user_entries;
use crate::services::server_sync_service::{require_server, sync_now};

/// このサーバを Web で使うか
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebAccess {
    /// ブラウザの画面が無いか、中身を読めない方式のサーバ
    Unavailable,
    Off,
    On,
    /// `On` で、アプリをまだ使っていない。アプリを足すには復旧鍵が要る
    OnlyWeb,
}

fn is_unavailable(error: &ServerSyncError) -> bool {
    matches!(
        error,
        ServerSyncError::NotThere(_) | ServerSyncError::ContentChanged
    )
}

pub async fn access<R>(
    repositories: &R,
    store: &impl SecretStore,
) -> Result<WebAccess, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    match repositories.web_key(&identity.connection, store).await {
        Ok(Some(key)) if key.is_web_only => Ok(WebAccess::OnlyWeb),
        Ok(Some(key)) if key.is_approved => Ok(WebAccess::On),
        Ok(_) => Ok(WebAccess::Off),
        Err(error) if is_unavailable(&error) => Ok(WebAccess::Unavailable),
        Err(error) => Err(error),
    }
}

/// ブラウザでの変更に、サーバが代わりに署名することを認める。認めてあれば何もしない
pub async fn turn_on<R>(repositories: &R, store: &impl SecretStore) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, user) = require_server(repositories).await?;
    let connection = &identity.connection;
    let key = repositories.make_web_key(connection, store).await?;
    if key.is_approved {
        return Ok(());
    }
    let entries = vec![repositories.approve_server_key(&user.id, &key.public_key)?];
    save_user_entries(repositories, user, entries.clone()).await?;
    repositories
        .add_server_keys(connection, &entries, store)
        .await
}

/// やめる。ブラウザはすべてサインアウトし、それまでの変更は残る
pub async fn turn_off<R>(repositories: &R, store: &impl SecretStore) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    let connection = &identity.connection;
    let Some(key) = repositories.web_key(connection, store).await? else {
        return Ok(());
    };
    if !key.is_approved {
        return Ok(());
    }
    // 失効は「ここまでの変更は認める」なので、これ以上増えないようにしてから、残らず受け取っておく
    for session in repositories.server_sessions(connection, store).await? {
        if session.is_browser {
            end(repositories, store, &session.id).await?;
        }
    }
    sync_now(repositories, store, &HashSet::new(), true).await?;
    let (_, user) = require_server(repositories).await?;
    let key_id = repositories
        .key_id_of(&key.public_key)
        .ok_or_else(|| ServiceError::ValidationError("The server's key is malformed".into()))?;
    let entries = vec![repositories.revoke_device_key(&user.id, &key_id)?];
    save_user_entries(repositories, user, entries.clone()).await?;
    repositories
        .add_server_keys(connection, &entries, store)
        .await
}

/// 承認を待っているブラウザ。Web で使えないサーバには無い
pub async fn waiting_browsers<R>(
    repositories: &R,
    store: &impl SecretStore,
) -> Result<Vec<WaitingBrowser>, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    match repositories
        .waiting_browsers(&identity.connection, store)
        .await
    {
        Err(error) if is_unavailable(&error) => Ok(Vec::new()),
        other => other,
    }
}

/// ブラウザを承認する。まだなら、サーバが代わりに署名することも認める
pub async fn approve_browser<R>(
    repositories: &R,
    store: &impl SecretStore,
    id: &str,
    confirmation_code: &str,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    let connection = &identity.connection;
    // 見比べた値が合わないうちは、鍵も認めない
    repositories
        .waiting_browsers(connection, store)
        .await?
        .into_iter()
        .find(|browser| browser.id == id && browser.confirmation_code == confirmation_code)
        .ok_or_else(|| ServiceError::NotFound("No such browser is waiting".to_string()))?;
    match access(repositories, store).await? {
        WebAccess::On | WebAccess::OnlyWeb => {}
        WebAccess::Off | WebAccess::Unavailable => turn_on(repositories, store).await?,
    }
    repositories
        .approve_browser(connection, id, confirmation_code, store)
        .await
}

/// ログイン中の端末とブラウザ。最近使った順
pub async fn sessions<R>(
    repositories: &R,
    store: &impl SecretStore,
) -> Result<Vec<ServerSession>, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    repositories
        .server_sessions(&identity.connection, store)
        .await
}

/// 端末かブラウザをサインアウトさせる（待っているブラウザを断るのも同じ）。もう無ければ何もしない
pub async fn end<R>(
    repositories: &R,
    store: &impl SecretStore,
    id: &str,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    match repositories
        .end_server_session(&identity.connection, id, store)
        .await
    {
        Err(ServerSyncError::NotThere(_)) => Ok(()),
        other => other,
    }
}

/// 画面を開いているブラウザ自身のサインアウト。うまくいけば、ページごと閉じるので戻らない
pub async fn leave<R>(repositories: &R, store: &impl SecretStore) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    repositories.sign_out(&identity.connection, store).await
}
