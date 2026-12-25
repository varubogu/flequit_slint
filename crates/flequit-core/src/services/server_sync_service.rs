//! 同期サーバへのログイン、②の登録、端末の承認、同期
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`

use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use flequit_model::models::accounts::account_user::{AccountUser, ServerLink};
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{DeviceId, ProjectId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_types::errors::service_error::ServiceError;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::server_sync::{
    PendingJoin, ServerConnection, ServerIdentity, ServerSyncError, ServerSyncReport,
};
use crate::ports::signing::SecretStore;
use crate::services::account_service::{self, SigningSetup, primary_registration};
use crate::services::folder_sync_service::{register_as_default, save_user_entries};
use crate::services::initialization_service;

/// 画面に出す、サーバとのつながり
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerStatus {
    pub url: Option<String>,
    pub email: Option<String>,
    /// 別の端末の②として参加し、承認を待っているときの確認コード
    pub confirmation_code: Option<String>,
}

/// ログインの結果
#[derive(Debug, Clone)]
pub enum LoginOutcome {
    /// 既定の②で登録した。そのために署名の鍵を作ったときは、復旧鍵を見せる
    Linked { new_keys: Option<SigningSetup> },
    /// アカウントの②として参加した。既存の端末の承認を待つ
    WaitingForApproval,
}

/// 承認待ちの端末
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerPendingDevice {
    pub id: String,
    pub device_name: String,
    pub confirmation_code: String,
}

/// サーバへ載せられる、既定の②のプロジェクト
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerProject {
    pub project_id: ProjectId,
    pub name: String,
    pub is_on_server: bool,
    /// メンバーがいるので、まだサーバでは同期できない
    pub is_shared: bool,
}

fn connection_of(link: &ServerLink) -> ServerConnection {
    ServerConnection {
        url: link.url.clone(),
        device_id: link.device_id,
    }
}

fn identity_of(connection: ServerConnection, user: &User) -> Result<ServerIdentity, ServiceError> {
    Ok(ServerIdentity {
        connection,
        user_id: user.id,
        root: user.signing_root.clone().ok_or_else(|| {
            ServiceError::ValidationError("The user has no signing keys".to_string())
        })?,
    })
}

impl PendingJoin {
    fn identity(&self) -> ServerIdentity {
        ServerIdentity {
            connection: ServerConnection {
                url: self.url.clone(),
                device_id: self.device_id,
            },
            user_id: self.user_id,
            root: self.root.clone(),
        }
    }
}

/// 既定の②が登録しているサーバ。今は 1 つだけを使う
async fn linked_server<R>(repositories: &R) -> Result<Option<(ServerIdentity, User)>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (registration, user) = primary_registration(repositories).await?;
    match registration.servers.first() {
        Some(link) => Ok(Some((identity_of(connection_of(link), &user)?, user))),
        None => Ok(None),
    }
}

async fn require_server<R>(repositories: &R) -> Result<(ServerIdentity, User), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    linked_server(repositories)
        .await?
        .ok_or_else(|| ServiceError::NotFound("No server is set".to_string()).into())
}

/// 既定の②の登録の、サーバの一覧を書き換える
async fn update_servers<R>(
    repositories: &R,
    update: impl FnOnce(&mut Vec<ServerLink>) + Send,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let mut account = initialization_service::load_current_account(repositories)
        .await?
        .ok_or_else(|| ServiceError::NotFound("No current account".to_string()))?;
    let now = Utc::now();
    let registration = account
        .users
        .iter_mut()
        .min_by_key(|registration| registration.order_index)
        .ok_or_else(|| ServiceError::NotFound("No registered user".to_string()))?;
    update(&mut registration.servers);
    registration.updated_at = now;
    let author = registration.user_id;
    account.updated_at = now;
    repositories
        .accounts()
        .save(&account, &author, &now)
        .await?;
    Ok(())
}

fn server_link(connection: &ServerConnection, email: &str) -> ServerLink {
    ServerLink {
        url: connection.url.clone(),
        device_id: connection.device_id,
        provider: Some("password".to_string()),
        email: Some(email.to_string()),
        created_at: Utc::now(),
    }
}

/// サーバとのつながりの様子
pub async fn status<R>(repositories: &R) -> Result<ServerStatus, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    if let Some(pending) = repositories.pending_join()? {
        return Ok(ServerStatus {
            confirmation_code: repositories.confirmation_code(&pending.root, &pending.public_key),
            url: Some(pending.url),
            email: Some(pending.email),
        });
    }
    let (registration, _) = primary_registration(repositories).await?;
    Ok(registration
        .servers
        .first()
        .map(|link| ServerStatus {
            url: Some(link.url.clone()),
            email: link.email.clone(),
            confirmation_code: None,
        })
        .unwrap_or_default())
}

/// ログインを始める。戻り値の URL をブラウザで開き、[`finish_login`] に渡す
pub async fn begin_login<R>(
    repositories: &R,
    url: &str,
    device_name: &str,
) -> Result<R::Login, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    // 同じサーバへのログインし直しでは、同じ端末として名乗る（前のセッションが置き換わる）
    let (registration, _) = primary_registration(repositories).await?;
    let known = match repositories.pending_join()? {
        Some(pending) => Some(pending.device_id),
        None => registration.servers.first().map(|link| link.device_id),
    };
    repositories
        .begin_login(url, &known.unwrap_or_default(), device_name)
        .await
}

/// ブラウザでのログインを待ち、アカウントに②を結び付ける
///
/// - ②の無いアカウント: 既定の②を結び付ける。鍵が無ければ作る
/// - 既定の②のアカウント: この端末を結び付け直す
/// - 別の②のアカウント: その②として参加し、承認を待つ
pub async fn finish_login<R, S>(
    repositories: &R,
    store: &S,
    login: R::Login,
) -> Result<LoginOutcome, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (connection, account) = repositories.finish_login(login, store).await?;
    let outcome = attach_user(repositories, store, &connection, account).await;
    if outcome.is_err()
        && let Err(error) = repositories.sign_out(&connection, store).await
    {
        tracing::warn!(%error, "could not undo a login that did not complete");
    }
    outcome
}

async fn attach_user<R, S>(
    repositories: &R,
    store: &S,
    connection: &ServerConnection,
    account: crate::ports::server_sync::ServerAccount,
) -> Result<LoginOutcome, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (registration, user) = primary_registration(repositories).await?;
    let is_mine = match &account.user {
        None => true,
        Some((id, root)) => *id == user.id && user.signing_root.as_ref() == Some(root),
    };
    if !is_mine {
        let (user_id, root) = account.user.expect("a linked account has a user");
        return join(
            repositories,
            store,
            PendingJoin {
                url: connection.url.clone(),
                device_id: connection.device_id,
                key_device_id: DeviceId::new(),
                user_id,
                root,
                public_key: String::new(),
                email: account.email,
            },
        )
        .await;
    }

    let new_keys = match user.signing_root {
        Some(_) => None,
        None => Some(account_service::set_up_signing(repositories, store).await?),
    };
    let (_, user) = primary_registration(repositories).await?;
    let identity = identity_of(connection.clone(), &user)?;
    let linked = repositories
        .link_user(
            &identity,
            &registration.device_id,
            &user.signing_keys,
            store,
        )
        .await?;
    if !linked.is_approved {
        repositories.request_approval(connection, store).await?;
    }
    let link = server_link(connection, &account.email);
    let replaced: Vec<ServerLink> = registration
        .servers
        .iter()
        .filter(|old| old.device_id != link.device_id)
        .cloned()
        .collect();
    update_servers(repositories, |servers| *servers = vec![link]).await?;
    repositories.set_pending_join(None)?;
    for old in &replaced {
        if let Err(error) = repositories.sign_out(&connection_of(old), store).await {
            tracing::warn!(%error, "could not sign out of the previous server");
        }
    }
    Ok(LoginOutcome::Linked { new_keys })
}

async fn join<R, S>(
    repositories: &R,
    store: &S,
    mut pending: PendingJoin,
) -> Result<LoginOutcome, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let account = initialization_service::load_current_account(repositories)
        .await?
        .ok_or_else(|| ServiceError::NotFound("No current account".to_string()))?;
    if account
        .users
        .iter()
        .any(|registration| registration.user_id == pending.user_id)
    {
        return Err(ServerSyncError::OtherUser);
    }
    // ログインし直しただけなら、見せた確認コードが変わらないように鍵を使い回す
    match repositories.pending_join()? {
        Some(earlier) if earlier.user_id == pending.user_id && earlier.root == pending.root => {
            pending.key_device_id = earlier.key_device_id;
            pending.public_key = earlier.public_key;
        }
        _ => {
            pending.public_key = repositories.create_device_key(&pending.key_device_id, store)?;
        }
    }
    let identity = pending.identity();
    repositories
        .link_user(&identity, &pending.key_device_id, &[], store)
        .await?;
    repositories
        .request_approval(&identity.connection, store)
        .await?;
    repositories.set_pending_join(Some(&pending))?;
    Ok(LoginOutcome::WaitingForApproval)
}

/// 承認されていれば、参加した②を登録して既定にする。まだなら `false`
async fn complete_join<R, S>(
    repositories: &R,
    store: &S,
    pending: &PendingJoin,
) -> Result<bool, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let identity = pending.identity();
    let account = repositories
        .server_account(&identity.connection, store)
        .await?;
    if !account.is_approved || !repositories.adopt_server_profile(&identity, store).await? {
        return Ok(false);
    }
    let account = initialization_service::load_current_account(repositories)
        .await?
        .ok_or_else(|| ServiceError::NotFound("No current account".to_string()))?;
    // 登録した直後に落ちて、待っている記録だけが残っていることがある
    if !account
        .users
        .iter()
        .any(|registration| registration.user_id == pending.user_id)
    {
        let mut registration = AccountUser::local(pending.user_id, 0, Utc::now());
        registration.device_id = pending.key_device_id;
        registration.email = Some(pending.email.clone());
        registration.public_key = Some(pending.public_key.clone());
        registration.servers = vec![server_link(&identity.connection, &pending.email)];
        register_as_default(repositories, account, registration).await?;
    }
    repositories.set_pending_join(None)?;
    repositories.activate_device_key(&pending.key_device_id, store)?;
    Ok(true)
}

/// サーバから抜ける。サーバのデータと手元のデータはどちらも残る
pub async fn sign_out<R, S>(repositories: &R, store: &S) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    if let Some(pending) = repositories.pending_join()? {
        repositories.set_pending_join(None)?;
        return repositories
            .sign_out(&pending.identity().connection, store)
            .await;
    }
    let Some((identity, _)) = linked_server(repositories).await? else {
        return Ok(());
    };
    update_servers(repositories, Vec::clear).await?;
    repositories.sign_out(&identity.connection, store).await
}

/// 復旧鍵でこの端末を承認する。サーバへの参加を待っていなければ `false`
pub async fn approve_with_recovery<R, S>(
    repositories: &R,
    store: &S,
    recovery_code: &str,
) -> Result<bool, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let Some(pending) = repositories.pending_join()? else {
        return Ok(false);
    };
    let entry = repositories.approve_with_recovery(
        &pending.user_id,
        &pending.root,
        recovery_code,
        &pending.public_key,
    )?;
    repositories
        .add_server_keys(&pending.identity().connection, &[entry], store)
        .await?;
    Ok(true)
}

/// 既定の②への、承認待ちの端末
pub async fn pending_devices<R, S>(
    repositories: &R,
    store: &S,
) -> Result<Vec<ServerPendingDevice>, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let Some((identity, _)) = linked_server(repositories).await? else {
        return Ok(Vec::new());
    };
    let requests = repositories
        .device_requests(&identity.connection, store)
        .await?;
    Ok(requests
        .into_iter()
        .filter_map(|request| {
            Some(ServerPendingDevice {
                confirmation_code: repositories
                    .confirmation_code(&identity.root, &request.public_key)?,
                id: request.id,
                device_name: request.device_name,
            })
        })
        .collect())
}

/// 承認待ちの端末を承認する。`confirmation_code` は利用者が見比べたもの
///
/// 画面に出した後でサーバが公開鍵をすり替えても、コードが変わるので承認しない。
pub async fn approve_device<R, S>(
    repositories: &R,
    store: &S,
    id: &str,
    confirmation_code: &str,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (identity, user) = require_server(repositories).await?;
    let requests = repositories
        .device_requests(&identity.connection, store)
        .await?;
    let public_key = requests
        .into_iter()
        .find(|request| request.id == id)
        .map(|request| request.public_key)
        .filter(|key| {
            repositories
                .confirmation_code(&identity.root, key)
                .as_deref()
                == Some(confirmation_code)
        })
        .ok_or_else(|| ServiceError::NotFound("No such approval request".to_string()))?;
    let entry = repositories.approve_device_key(&user.id, &public_key)?;
    save_user_entries(repositories, user, vec![entry.clone()]).await?;
    repositories
        .add_server_keys(&identity.connection, &[entry], store)
        .await
}

/// 承認待ちの端末を断る
pub async fn reject_device<R, S>(
    repositories: &R,
    store: &S,
    id: &str,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (identity, _) = require_server(repositories).await?;
    repositories
        .remove_server_device_request(&identity.connection, id, store)
        .await
}

/// サーバと同期する。サーバを使っていないか、承認を待っている間は `None`
///
/// `manual_projects` は「手動」にしたプロジェクト。`manual_run`（「今すぐ同期」）のときだけ送受信する。
pub async fn sync_now<R, S>(
    repositories: &R,
    store: &S,
    manual_projects: &HashSet<ProjectId>,
    manual_run: bool,
) -> Result<Option<ServerSyncReport>, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let mut has_joined = false;
    if let Some(pending) = repositories.pending_join()? {
        if !complete_join(repositories, store, &pending).await? {
            return Ok(None);
        }
        has_joined = true;
    }
    let Some((identity, user)) = linked_server(repositories).await? else {
        return Ok(None);
    };

    // 鍵の一覧はサーバと端末で足りない方を埋める。続く荷の署名を、どちらも確かめられるように先に行う
    let on_server = repositories.server_keys(&identity, store).await?;
    let missing: Vec<String> = user
        .signing_keys
        .iter()
        .filter(|entry| !on_server.contains(entry))
        .cloned()
        .collect();
    if !missing.is_empty() {
        send_keys(repositories, store, &identity.connection, &missing).await?;
    }

    let nothing = HashSet::new();
    let skip = if manual_run {
        &nothing
    } else {
        manual_projects
    };
    let mut report = repositories.sync_server(&identity, skip, store).await?;

    // 復旧鍵での承認のように、サーバにだけ届いた項目
    let (_, user) = primary_registration(repositories).await?;
    let missing: Vec<String> = on_server
        .into_iter()
        .filter(|entry| !user.signing_keys.contains(entry))
        .collect();
    if user.id == identity.user_id && !missing.is_empty() {
        save_user_entries(repositories, user, missing).await?;
    }
    report.received.user_rebuilt |= has_joined;
    Ok(Some(report))
}

/// まとめて断られたら 1 つずつ送る。サーバが受け取らない項目（失効した鍵の承認）が、ほかを止めないようにする
async fn send_keys<R, S>(
    repositories: &R,
    store: &S,
    connection: &ServerConnection,
    entries: &[String],
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    match repositories
        .add_server_keys(connection, entries, store)
        .await
    {
        Err(ServerSyncError::Refused(_)) => {}
        other => return other,
    }
    for entry in entries {
        match repositories
            .add_server_keys(connection, std::slice::from_ref(entry), store)
            .await
        {
            Err(ServerSyncError::Refused(reason)) => {
                tracing::warn!(%reason, "the server did not take a key entry");
            }
            other => other?,
        }
    }
    Ok(())
}

/// 既定の②が所有するプロジェクトと、サーバに載っているか
pub async fn projects<R>(repositories: &R) -> Result<Vec<ServerProject>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let Some((identity, user)) = linked_server(repositories).await? else {
        return Ok(Vec::new());
    };
    let on_server = repositories.server_projects(&identity.connection)?;
    let mut projects = Vec::new();
    for (project_id, name) in
        crate::services::folder_sync_service::owned_projects(repositories).await?
    {
        let is_shared = repositories
            .project_members(&project_id)
            .await?
            .iter()
            .any(|member| member.user_id != user.id);
        projects.push(ServerProject {
            is_on_server: on_server.contains(&project_id),
            project_id,
            name,
            is_shared,
        });
    }
    Ok(projects)
}

/// プロジェクトをサーバへ載せるか、サーバから消す
pub async fn set_project_on_server<R, S>(
    repositories: &R,
    store: &S,
    project_id: &ProjectId,
    on_server: bool,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (identity, _) = require_server(repositories).await?;
    if !on_server {
        return repositories
            .remove_server_project(&identity, project_id, store)
            .await;
    }
    match projects(repositories)
        .await?
        .into_iter()
        .find(|project| project.project_id == *project_id)
    {
        None => Err(ServiceError::NotFound("Not a project of this user".to_string()).into()),
        Some(project) if project.is_shared => Err(ServerSyncError::SharedProject),
        Some(_) => {
            repositories
                .add_server_project(&identity, project_id, store)
                .await
        }
    }
}

/// サーバへ送っていない変更のあるプロジェクト
pub async fn unsent_projects<R>(repositories: &R) -> Result<HashSet<ProjectId>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match linked_server(repositories).await? {
        Some((identity, _)) => Ok(repositories
            .unsent_server_projects(&identity.connection)
            .await?),
        None => Ok(HashSet::new()),
    }
}

/// 通信に失敗した後、次に試すまでの間隔。1 秒から倍ずつ、最大 5 分
///
/// `spread` は 0 から 1 の乱数。多くの端末が同時に戻ってサーバを再び止めないように、間隔をばらつかせる。
pub fn retry_delay(failures: u32, spread: f64) -> Duration {
    const LONGEST: f64 = 300.0;
    let base = 2f64.powi(failures.saturating_sub(1).min(16) as i32);
    Duration::from_secs_f64(base.min(LONGEST) * (0.5 + 0.5 * spread.clamp(0.0, 1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_slow_down_to_five_minutes() {
        assert_eq!(retry_delay(1, 1.0), Duration::from_secs(1));
        assert_eq!(retry_delay(4, 1.0), Duration::from_secs(8));
        assert_eq!(retry_delay(4, 0.0), Duration::from_secs(4));
        assert_eq!(retry_delay(1000, 1.0), Duration::from_secs(300));
    }
}
