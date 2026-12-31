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
    /// サーバの運営者には中身が読めないか。まだ知らなければ `None`
    pub hides_content: Option<bool>,
    /// 運営者にも読めないサーバなのに、復旧鍵で中身を取り戻す用意が無い。復旧鍵を 1 度入力してもらう
    pub lacks_recovery: bool,
    /// 運営者が、自分には中身が読めない方式に変えているところ
    pub is_hiding: bool,
    /// 運営者が中身を読める方式に変えようとしていて、同意を待っている
    pub asks_to_read: bool,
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
    /// ほかにメンバーがいる。サーバから消すと、その人たちの同期が止まる
    pub is_shared: bool,
}

fn connection_of(link: &ServerLink) -> ServerConnection {
    ServerConnection {
        url: link.url.clone(),
        device_id: link.device_id,
    }
}

fn identity_of(
    connection: ServerConnection,
    key_device_id: DeviceId,
    user: &User,
) -> Result<ServerIdentity, ServiceError> {
    Ok(ServerIdentity {
        connection,
        key_device_id,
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
            key_device_id: self.key_device_id,
            user_id: self.user_id,
            root: self.root.clone(),
        }
    }
}

/// 既定の②が登録しているサーバ。今は 1 つだけを使う
pub(crate) async fn linked_server<R>(
    repositories: &R,
) -> Result<Option<(ServerIdentity, User)>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (registration, user) = primary_registration(repositories).await?;
    match registration.servers.first() {
        Some(link) => Ok(Some((
            identity_of(connection_of(link), registration.device_id, &user)?,
            user,
        ))),
        None => Ok(None),
    }
}

pub(crate) async fn require_server<R>(
    repositories: &R,
) -> Result<(ServerIdentity, User), ServerSyncError>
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
        let privacy = repositories.server_privacy(&pending.identity().connection)?;
        return Ok(ServerStatus {
            confirmation_code: repositories.confirmation_code(&pending.root, &pending.public_key),
            hides_content: privacy.hides_content,
            lacks_recovery: false,
            is_hiding: false,
            asks_to_read: false,
            url: Some(pending.url),
            email: Some(pending.email),
        });
    }
    let (registration, user) = primary_registration(repositories).await?;
    let Some(link) = registration.servers.first() else {
        return Ok(ServerStatus::default());
    };
    let privacy = repositories.server_privacy(&connection_of(link))?;
    let has_recovery = user.signing_root.as_deref().is_some_and(|root| {
        repositories.has_recovery_receive_key(&user.id, root, &user.signing_keys)
    });
    Ok(ServerStatus {
        url: Some(link.url.clone()),
        email: link.email.clone(),
        confirmation_code: None,
        hides_content: privacy.hides_content,
        lacks_recovery: (privacy.hides_content == Some(true) || privacy.is_about_to_hide)
            && !has_recovery,
        is_hiding: privacy.is_about_to_hide && privacy.hides_content == Some(false),
        asks_to_read: privacy.asks_to_read,
    })
}

/// 運営者が中身を読める方式に変わることに同意する。準備は次の同期で行う
pub async fn let_server_read<R>(repositories: &R) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    Ok(repositories.let_server_read(&identity.connection)?)
}

/// ログイン方法を変えるページの URL。ブラウザで開くと、サーバがログインし直しを求める
///
/// 承認を待っている端末でも開ける。ページは端末の承認によらず、アカウントの人が使う。
pub async fn account_page<R>(repositories: &R) -> Result<String, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let url = match repositories.pending_join()? {
        Some(pending) => pending.url,
        None => require_server(repositories).await?.0.connection.url,
    };
    Ok(format!("{}/account", url.trim_end_matches('/')))
}

/// ログインを始める。戻り値の URL をブラウザで開き、[`finish_login`] に渡す
///
/// `redirect` は、OS がアプリへ渡せる戻り先。渡したら、届いたアドレスを `accept` で受け取ってから
/// [`finish_login`] に渡す。
pub async fn begin_login<R>(
    repositories: &R,
    url: &str,
    device_name: &str,
    redirect: Option<&str>,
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
        .begin_login(url, &known.unwrap_or_default(), device_name, redirect)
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
    publish_receive_key(repositories, store).await?;
    let (_, user) = primary_registration(repositories).await?;
    let identity = identity_of(connection.clone(), registration.device_id, &user)?;
    let linked = repositories
        .link_user(&identity, &user.signing_keys, store)
        .await?;
    if !linked.is_approved {
        repositories.request_approval(&identity, store).await?;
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

/// この端末の受け取り鍵が鍵の一覧に無ければ載せる。端末鍵がまだ有効でなければ、承認を待つ
async fn publish_receive_key<R, S>(repositories: &R, store: &S) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (registration, user) = primary_registration(repositories).await?;
    let own_key = registration
        .public_key
        .as_deref()
        .and_then(|key| repositories.key_id_of(key));
    let is_valid = user.signing_root.as_deref().is_some_and(|root| {
        repositories
            .describe_keys(&user.id, root, &user.signing_keys)
            .iter()
            .any(|key| Some(&key.key_id) == own_key.as_ref() && !key.revoked)
    });
    if !is_valid {
        return Ok(());
    }
    match repositories.receive_key_entry(&user.id, &registration.device_id, store)? {
        Some(entry) if !user.signing_keys.contains(&entry) => {
            save_user_entries(repositories, user, vec![entry]).await
        }
        _ => Ok(()),
    }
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
    repositories.link_user(&identity, &[], store).await?;
    repositories.request_approval(&identity, store).await?;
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
    let (user, root) = (&pending.user_id, &pending.root);
    let mut entries =
        vec![repositories.approve_with_recovery(user, root, recovery_code, &pending.public_key)?];
    entries.extend(repositories.receive_key_entry(user, &pending.key_device_id, store)?);
    entries.push(repositories.recovery_receive_key_entry(user, root, recovery_code)?);
    let identity = pending.identity();
    repositories
        .add_server_keys(&identity.connection, &entries, store)
        .await?;
    repositories
        .recover_server_keys(&identity, recovery_code, store)
        .await?;
    Ok(true)
}

/// 端末をすべて失っても、運営者に読めないサーバの中身を復旧鍵で取り戻せるようにする
pub async fn prepare_recovery<R, S>(
    repositories: &R,
    store: &S,
    recovery_code: &str,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (identity, user) = require_server(repositories).await?;
    let entry = repositories.recovery_receive_key_entry(&user.id, &identity.root, recovery_code)?;
    if !user.signing_keys.contains(&entry) {
        save_user_entries(repositories, user, vec![entry.clone()]).await?;
    }
    repositories
        .add_server_keys(&identity.connection, &[entry], store)
        .await?;
    repositories.share_server_keys(&identity, store).await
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
    let request = requests
        .into_iter()
        .find(|request| request.id == id)
        .filter(|request| {
            repositories
                .confirmation_code(&identity.root, &request.public_key)
                .as_deref()
                == Some(confirmation_code)
                && repositories.is_receive_key_of(
                    &user.id,
                    &request.public_key,
                    &request.receive_key,
                )
        })
        .ok_or_else(|| ServiceError::NotFound("No such approval request".to_string()))?;
    let entries = vec![
        repositories.approve_device_key(&user.id, &request.public_key)?,
        request.receive_key,
    ];
    save_user_entries(repositories, user, entries.clone()).await?;
    repositories
        .add_server_keys(&identity.connection, &entries, store)
        .await?;
    // 承認は済んだ。鍵を配れなくても、次の同期が配り直す
    if let Err(error) = repositories.share_server_keys(&identity, store).await {
        tracing::warn!(%error, "could not hand the keys to the new device yet");
    }
    Ok(())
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
    if linked_server(repositories).await?.is_some() {
        publish_receive_key(repositories, store).await?;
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

/// サーバの更新の合図を受け取り始める。承認を待っている間も、その結果を知るために使える。
/// サーバを使っていなければ `None`
///
/// 合図は中身を持たない。受け取ったら [`sync_now`] を行う。つなぐまでに届いた分は合図にならないので、
/// つながった後にも 1 度行う。
pub async fn notices<R, S>(
    repositories: &R,
    store: &S,
) -> Result<Option<R::Notices>, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let connection = match repositories.pending_join()? {
        Some(pending) => pending.identity().connection,
        None => match linked_server(repositories).await? {
            Some((identity, _)) => identity.connection,
            None => return Ok(None),
        },
    };
    Ok(Some(repositories.server_notices(&connection, store).await?))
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
            .any(|member| member.user_id != user.id && !member.deleted);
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
