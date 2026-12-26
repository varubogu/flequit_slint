//! Settings > Data sync: logging in to a sync server, what is kept there, and
//! approving devices that logged in.
//!
//! Syncing runs along with the folders (see the parent module). After a failure
//! the automatic runs wait longer and longer, up to 5 minutes; a login that is
//! no longer valid is not retried until the user logs in again.
//!
//! Design: `docs/ja/develop/design/data/server-sync.md`

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::project_sharing_facades::MemberRequestView;
use flequit_core::facades::server_sharing_facades as server_sharing;
use flequit_core::facades::server_sync_facades::{
    self as server_sync, LoginOutcome, ServerLogin, ServerSyncError,
};
use flequit_model::types::id_types::ProjectId;
use flequit_platform::{Capability, Platform};
use slint::{ModelRc, SharedString, VecModel};
use tokio::task::AbortHandle;

use super::{Context, post, sync};
use crate::bindings::{
    Actions, PendingDeviceItem, ServerContent, ServerProjectItem, SettingsCategory,
};
use crate::error::UiError;
use crate::viewmodels::app::account::{self, PlatformSecretStore};
use crate::viewmodels::app::report_error;

/// What the server part remembers between runs.
#[derive(Default)]
pub(super) struct ServerRuns {
    /// Failures in a row.
    failures: u32,
    /// Automatic runs wait until then.
    retry_at: Option<Instant>,
    /// Automatic runs would fail the same way until the user does something.
    is_blocked: bool,
    /// The login waiting for the browser.
    login: Option<AbortHandle>,
}

impl ServerRuns {
    fn may_run(&self) -> bool {
        !self.is_blocked && self.retry_at.is_none_or(|at| at <= Instant::now())
    }

    fn note_failure(&mut self) {
        self.failures = self.failures.saturating_add(1);
        let delay = server_sync::retry_delay(self.failures, spread());
        self.retry_at = Some(Instant::now() + delay);
    }

    fn note_success(&mut self) {
        self.failures = 0;
        self.retry_at = None;
        self.is_blocked = false;
    }
}

/// A number from 0 to 1 that differs between devices and runs.
fn spread() -> f64 {
    f64::from(uuid::Uuid::new_v4().as_fields().0) / f64::from(u32::MAX)
}

fn runs<R>(context: &Context<R>) -> std::sync::MutexGuard<'_, ServerRuns> {
    context.server.lock().expect("server runs poisoned")
}

pub(super) fn available(platform: &dyn Platform) -> bool {
    let caps = platform.capabilities();
    caps.has(Capability::BrowserLogin) && caps.has(Capability::CredentialStore)
}

pub(super) fn store<R>(context: &Context<R>) -> PlatformSecretStore {
    PlatformSecretStore(Arc::clone(&context.platform))
}

pub(super) fn ui_error(error: ServerSyncError) -> UiError {
    let code = match error {
        ServerSyncError::BadAddress(_) => "server.bad-address",
        ServerSyncError::Unreachable(_) => "server.unreachable",
        ServerSyncError::LoginRequired => "server.login-required",
        ServerSyncError::NotApproved => "server.not-approved",
        ServerSyncError::OtherUser => "server.other-user",
        ServerSyncError::InviteUnusable => "server.invite-unusable",
        ServerSyncError::OtherServer(_) => "server.other-server",
        ServerSyncError::ContentChanged => "server.content-changed",
        ServerSyncError::Refused(_) | ServerSyncError::NotThere(_) | ServerSyncError::Outdated => {
            "server.refused"
        }
        ServerSyncError::Local(error) => return UiError::from(error),
    };
    UiError::domain(code, error.to_string())
}

/// Shows the failure in the server section.
fn show_problem<R>(context: &Context<R>, error: ServerSyncError, what: &'static str) {
    let error = ui_error(error);
    tracing::warn!(%error, "{what}");
    let code = SharedString::from(error.code());
    post(&context.weak, move |settings| {
        settings.set_server_problem(code);
    });
}

/// Whether an automatic run is due after a failure.
pub(super) fn is_retry_due<R>(context: &Context<R>) -> bool {
    let runs = runs(context);
    runs.retry_at.is_some() && runs.may_run()
}

/// Projects on the server with changes it does not have yet.
pub(super) async fn unsent<R>(context: &Context<R>) -> HashSet<ProjectId>
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    server_sync::unsent_projects(context.repositories.as_ref())
        .await
        .unwrap_or_default()
}

/// Whether sending unsent changes now has a chance to work.
pub(super) fn may_send<R>(context: &Context<R>) -> bool {
    runs(context).may_run()
}

/// Syncs with the server when one is set. Returns whether anything shown was
/// rebuilt from what arrived.
pub(super) async fn sync_server<R>(
    context: &Context<R>,
    manual: &HashSet<ProjectId>,
    manual_run: bool,
) -> bool
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    if !available(context.platform.as_ref()) || (!manual_run && !runs(context).may_run()) {
        return false;
    }
    let repositories = context.repositories.as_ref();
    let is_set = matches!(
        server_sync::status(repositories).await,
        Ok(ref status) if status.url.is_some()
    );
    if !is_set {
        return false;
    }
    post(&context.weak, |settings| settings.set_server_busy(true));
    let result = server_sync::sync_now(repositories, &store(context), manual, manual_run).await;
    post(&context.weak, |settings| settings.set_server_busy(false));
    let report = match result {
        Ok(Some(report)) => report,
        // Waiting for the approval of this device.
        Ok(None) => {
            runs(context).note_success();
            post(&context.weak, |settings| {
                settings.set_server_problem(SharedString::new());
            });
            return false;
        }
        Err(error) => {
            {
                let mut runs = runs(context);
                match error {
                    ServerSyncError::LoginRequired | ServerSyncError::NotApproved => {
                        runs.is_blocked = true;
                    }
                    _ => runs.note_failure(),
                }
            }
            show_problem(context, error, "server sync failed");
            return false;
        }
    };
    if report.refused.is_some() {
        runs(context).note_failure();
    } else {
        runs(context).note_success();
    }
    let problem = if report.refused.is_some() {
        "server.refused"
    } else {
        ""
    };
    let applied = report.received.applied_changes as i32;
    let held = report.received.quarantined_changes as i32;
    let sent = report.sent_items as i32;
    let is_waiting_for_keys = report.is_waiting_for_keys;
    post(&context.weak, move |settings| {
        settings.set_server_problem(problem.into());
        settings.set_server_ran(true);
        settings.set_server_applied(applied);
        settings.set_server_held(held);
        settings.set_server_sent(sent);
        settings.set_server_waiting_for_keys(is_waiting_for_keys);
    });
    // A just-approved device starts signing once its key is accepted.
    account::activate_signing(&context.weak, repositories, &context.platform).await;
    !report.received.rebuilt_projects.is_empty() || report.received.user_rebuilt
}

/// Devices that logged in and wait for the default user's approval. Asks the
/// server, so only while it answers.
pub(super) async fn pending_devices<R>(context: &Context<R>) -> Vec<PendingDeviceItem>
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    if !available(context.platform.as_ref()) || !runs(context).may_run() {
        return Vec::new();
    }
    match server_sync::pending_devices(context.repositories.as_ref(), &store(context)).await {
        Ok(devices) => devices
            .into_iter()
            .map(|device| PendingDeviceItem {
                device_id: device.id.into(),
                device_name: device.device_name.into(),
                code: device.confirmation_code.into(),
                on_server: true,
            })
            .collect(),
        Err(error) => {
            tracing::debug!(%error, "could not ask for waiting devices");
            Vec::new()
        }
    }
}

/// People asking to join the default user's projects on the server.
pub(super) async fn member_requests<R>(context: &Context<R>) -> Vec<(ProjectId, MemberRequestView)>
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    if !available(context.platform.as_ref()) || !runs(context).may_run() {
        return Vec::new();
    }
    server_sharing::member_requests(context.repositories.as_ref(), &store(context))
        .await
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "could not ask who wants to join");
            Vec::new()
        })
}

/// Publishes the server and its projects. Returns the confirmation code while
/// this device waits for approval.
pub(super) async fn refresh<R>(context: &Context<R>) -> Option<String>
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let repositories = context.repositories.as_ref();
    let status = server_sync::status(repositories).await.unwrap_or_default();
    let projects: Vec<ServerProjectItem> = server_sync::projects(repositories)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|project| ServerProjectItem {
            project_id: project.project_id.to_string().into(),
            name: project.name.into(),
            on_server: project.is_on_server,
            shared: project.is_shared,
        })
        .collect();
    let is_waiting = status.confirmation_code.is_some();
    let content = content_of(status.hides_content);
    post(&context.weak, move |settings| {
        // While logging in, the server being logged in to is shown.
        if !settings.get_server_login_open() {
            settings.set_server_content(content);
        }
        settings.set_server_lacks_recovery(status.lacks_recovery);
        settings.set_server_is_hiding(status.is_hiding);
        settings.set_server_asks_to_read(status.asks_to_read);
        settings.set_server_url(status.url.unwrap_or_default().into());
        settings.set_server_email(status.email.unwrap_or_default().into());
        settings.set_server_waiting(is_waiting);
        settings.set_server_projects(ModelRc::new(VecModel::from(projects)));
    });
    status.confirmation_code
}

/// Approves this device with the recovery key when it waits to join a user on
/// the server. `false` when it does not wait for that.
pub(super) async fn approve_with_recovery<R>(
    context: &Context<R>,
    code: &str,
) -> Result<bool, UiError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    server_sync::approve_with_recovery(context.repositories.as_ref(), &store(context), code)
        .await
        .map_err(ui_error)
}

fn content_of(hides_content: Option<bool>) -> ServerContent {
    match hides_content {
        None => ServerContent::Unknown,
        Some(false) => ServerContent::Readable,
        Some(true) => ServerContent::Sealed,
    }
}

async fn log_in<R>(context: &Context<R>, url: &str) -> Result<LoginOutcome, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let repositories = context.repositories.as_ref();
    let login = server_sync::begin_login(repositories, url, &super::device_name()).await?;
    let content = content_of(Some(login.hides_content()));
    post(&context.weak, move |settings| {
        settings.set_server_content(content);
    });
    if let Err(error) = context.platform.open_url(login.page()) {
        tracing::warn!(%error, "could not open the login page");
        report_error(&context.weak, "platform.failed");
    }
    server_sync::finish_login(repositories, &store(context), login).await
}

fn show_login<R>(context: &Context<R>, is_open: bool) {
    post(&context.weak, move |settings| {
        settings.set_server_login_open(is_open);
        if is_open {
            settings.set_server_problem(SharedString::new());
            settings.set_server_content(ServerContent::Unknown);
        }
    });
}

pub(super) fn bind<R>(context: &Context<R>, actions: &Actions<'_>)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    {
        let context = context.clone();
        actions.on_connect_server(move |url| {
            let context = context.clone();
            show_login(&context, true);
            let task = context.runtime.spawn({
                let context = context.clone();
                async move {
                    let outcome = log_in(&context, &url).await;
                    show_login(&context, false);
                    match outcome {
                        Ok(LoginOutcome::Linked { new_keys }) => {
                            if let Some(setup) = new_keys {
                                // The recovery key is shown once, on the account page.
                                post(&context.weak, move |settings| {
                                    settings.set_signing_fingerprint(setup.fingerprint.into());
                                    settings.set_signing_recovery_code(setup.recovery_code.into());
                                    settings.set_selected_category(SettingsCategory::Account);
                                });
                            }
                        }
                        Ok(LoginOutcome::WaitingForApproval) => {}
                        Err(error) => {
                            show_problem(&context, error, "login failed");
                            super::refresh(&context).await;
                            return;
                        }
                    }
                    runs(&context).note_success();
                    post(&context.weak, |settings| {
                        settings.set_join_server(SharedString::new());
                    });
                    let repositories = context.repositories.as_ref();
                    account::load(&context.weak, &context.state, repositories).await;
                    sync(context, true).await;
                }
            });
            if let Some(earlier) = runs(&context).login.replace(task.abort_handle()) {
                earlier.abort();
            }
        });
    }

    {
        let context = context.clone();
        actions.on_cancel_server_login(move || {
            if let Some(login) = runs(&context).login.take() {
                login.abort();
            }
            show_login(&context, false);
            // Shows the server this device is on again.
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                super::refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_disconnect_server(move || {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                post(&context.weak, |settings| {
                    settings.set_server_problem(SharedString::new());
                });
                {
                    let _running = context.running.lock().await;
                    // Without the server the device still forgets its login.
                    if let Err(error) =
                        server_sync::sign_out(context.repositories.as_ref(), &store(&context)).await
                    {
                        show_problem(&context, error, "could not tell the server to sign out");
                    }
                }
                runs(&context).note_success();
                post(&context.weak, |settings| {
                    settings.set_server_ran(false);
                    settings.set_server_waiting_for_keys(false);
                });
                super::update_unsent(&context).await;
                super::refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_set_project_on_server(move |project_id, on_server| {
            let context = context.clone();
            let Ok(project_id) = ProjectId::try_from_str(&project_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                let result = {
                    let _running = context.running.lock().await;
                    server_sync::set_project_on_server(
                        context.repositories.as_ref(),
                        &store(&context),
                        &project_id,
                        on_server,
                    )
                    .await
                };
                if let Err(error) = result {
                    show_problem(&context, error, "could not change what is on the server");
                    // Puts the checkbox back.
                    super::refresh(&context).await;
                    return;
                }
                sync(context, true).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_prepare_server_recovery(move |code| {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                let result = {
                    let _running = context.running.lock().await;
                    server_sync::prepare_recovery(
                        context.repositories.as_ref(),
                        &store(&context),
                        &code,
                    )
                    .await
                };
                if let Err(error) = result {
                    let error = ui_error(error);
                    tracing::warn!(%error, "could not prepare the recovery key");
                    report_error(&context.weak, error.code());
                }
                super::refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_let_server_read(move || {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                let result = {
                    let _running = context.running.lock().await;
                    server_sync::let_server_read(context.repositories.as_ref()).await
                };
                if let Err(error) = result {
                    let error = ui_error(error);
                    tracing::warn!(%error, "could not keep the consent");
                    report_error(&context.weak, error.code());
                    return;
                }
                // The sync gives the server what it needs.
                sync(context, true).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_approve_server_device(move |id, code| {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                let repositories = context.repositories.as_ref();
                let approved = server_sync::approve_device(
                    repositories,
                    &store(&context),
                    id.as_str(),
                    code.as_str(),
                )
                .await;
                if let Err(error) = approved {
                    report_error(&context.weak, ui_error(error).code());
                }
                sync(context, true).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_reject_server_device(move |id| {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                let repositories = context.repositories.as_ref();
                if let Err(error) =
                    server_sync::reject_device(repositories, &store(&context), id.as_str()).await
                {
                    report_error(&context.weak, ui_error(error).code());
                }
                super::refresh(&context).await;
            });
        });
    }
}

/// Shared by the clones of [`Context`].
pub(super) type SharedRuns = Arc<Mutex<ServerRuns>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_holds_back_automatic_runs_until_the_retry() {
        let mut runs = ServerRuns::default();
        assert!(runs.may_run());
        runs.note_failure();
        assert!(!runs.may_run());
        runs.note_success();
        assert!(runs.may_run());
    }

    #[test]
    fn a_lost_login_stops_automatic_runs() {
        let mut runs = ServerRuns {
            is_blocked: true,
            ..Default::default()
        };
        assert!(!runs.may_run());
        runs.note_success();
        assert!(runs.may_run());
    }
}
