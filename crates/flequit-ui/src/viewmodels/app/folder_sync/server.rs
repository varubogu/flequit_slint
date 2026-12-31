//! Settings > Data sync: logging in to a sync server, what is kept there, and
//! approving devices that logged in.
//!
//! Syncing runs along with the folders (see the parent module). After a failure
//! the automatic runs wait longer and longer, up to 5 minutes; a login that is
//! no longer valid is not retried until the user logs in again.
//!
//! While the server signals changes ([`listen`]), each signal starts a run and
//! the regular check happens every 5 minutes. A signal says nothing more, so
//! missing one only means waiting for that check. On a phone the connection is
//! closed while another app is in front.
//!
//! Design: `docs/ja/develop/design/data/server-sync.md`, `server-events.md`

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::project_sharing_facades::MemberRequestView;
use flequit_core::facades::server_sharing_facades as server_sharing;
use flequit_core::facades::server_sync_facades::{
    self as server_sync, LoginOutcome, ServerLogin, ServerNotices, ServerSyncError,
};
use flequit_core::facades::web_access_facades as web_access;
use flequit_model::types::id_types::ProjectId;
use flequit_platform::runtime::{Instant, TaskHandle, sleep, timeout};
use flequit_platform::{Capability, LoginReturns, Platform};
use slint::{ModelRc, SharedString, VecModel};

use super::{Context, post, sync};
use crate::bindings::{
    Actions, PendingDeviceItem, ServerContent, ServerProjectItem, SettingsCategory, WebAccessState,
};
use crate::error::UiError;
use crate::viewmodels::app::account::{self, PlatformSecretStore};
use crate::viewmodels::app::report_error;

/// How often the server is checked while it signals changes.
const QUIET_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Signals within this time lead to one run.
const GATHER: Duration = Duration::from_millis(500);
/// How often a waiting task looks whether it is still wanted.
const TICK: Duration = Duration::from_secs(3);
/// A connection that lasted this long worked; an earlier end counts as a failure.
const STEADY: Duration = Duration::from_secs(60);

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
    login: Option<TaskHandle>,
    /// Changes with every login and sign-out.
    generation: u32,
    /// When the last run succeeded since the login.
    synced_at: Option<Instant>,
    /// Signals of changes come through.
    is_listening: bool,
    /// What the server said last.
    pending: Vec<PendingDeviceItem>,
    requests: Vec<(ProjectId, MemberRequestView)>,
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
        self.synced_at = Some(Instant::now());
    }

    /// After a login or a sign-out.
    fn start_over(&mut self) {
        *self = Self {
            login: self.login.take(),
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    /// Whether the regular check can wait, because signals would tell.
    fn is_quiet(&self) -> bool {
        self.is_listening
            && self.failures == 0
            && self
                .synced_at
                .is_some_and(|at| at.elapsed() < QUIET_INTERVAL)
    }

    /// Whether connecting for signals has a chance to work.
    fn may_listen(&self) -> bool {
        self.synced_at.is_some() && self.may_run()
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
    keeps_everything(platform)
        || caps.has(Capability::BrowserLogin) && caps.has(Capability::CredentialStore)
}

/// Whether the server is the only place the data is kept, as in a browser.
pub(super) fn keeps_everything(platform: &dyn Platform) -> bool {
    platform.capabilities().has(Capability::ServerStorage)
}

pub(super) fn store<R>(context: &Context<R>) -> PlatformSecretStore {
    PlatformSecretStore(Arc::clone(&context.platform))
}

pub(in crate::viewmodels::app) fn ui_error(error: ServerSyncError) -> UiError {
    let code = match error {
        ServerSyncError::BadAddress(_) => "server.bad-address",
        ServerSyncError::Unreachable(_) => "server.unreachable",
        ServerSyncError::LoginRequired => "server.login-required",
        ServerSyncError::NotApproved => "server.not-approved",
        ServerSyncError::OtherUser => "server.other-user",
        ServerSyncError::InviteUnusable => "server.invite-unusable",
        ServerSyncError::OtherServer(_) => "server.other-server",
        ServerSyncError::ContentChanged => "server.content-changed",
        ServerSyncError::Full => "server.full",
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

/// Lets the next automatic run go ahead although the last one failed.
pub(super) fn retry_now<R>(context: &Context<R>) {
    let mut runs = runs(context);
    runs.failures = 0;
    runs.retry_at = None;
}

/// Whether the regular check can leave the server alone.
pub(super) fn is_quiet<R>(context: &Context<R>) -> bool {
    runs(context).is_quiet()
}

fn is_open<R>(context: &Context<R>) -> bool {
    context.weak.upgrade_in_event_loop(|_| {}).is_ok()
}

/// Syncs whenever the server signals a change, for as long as the window lives.
/// Connects again when the connection ends, more and more slowly while that
/// does not work; the regular runs go on meanwhile. Only while the app is in
/// front.
pub(super) async fn listen<R>(context: Context<R>)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let mut failures = 0;
    while is_open(&context) {
        let visit = context.foreground.visits();
        let generation = {
            let runs = runs(&context);
            let may_listen = context.foreground.is_in_front() && runs.may_listen();
            may_listen.then_some(runs.generation)
        };
        let Some(generation) = generation else {
            failures = 0;
            sleep(TICK).await;
            continue;
        };
        let started = Instant::now();
        match server_sync::notices(context.repositories.as_ref(), &store(&context)).await {
            Ok(Some(notices)) => follow(&context, notices, generation, visit).await,
            Ok(None) => {}
            Err(error) => tracing::debug!(%error, "the server signals no changes"),
        }
        if !context.foreground.has_stayed(visit) {
            // Closed on purpose, not a failure.
            continue;
        }
        failures = match started.elapsed() >= STEADY {
            true => 1,
            false => failures + 1,
        };
        let retry_at = Instant::now() + server_sync::retry_delay(failures, spread());
        while is_wanted(&context, generation, visit) {
            let left = retry_at.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            sleep(left.min(TICK)).await;
        }
    }
}

/// Whether a connection for signals made then is still of use.
fn is_wanted<R>(context: &Context<R>, generation: u32, visit: u32) -> bool {
    is_open(context)
        && runs(context).generation == generation
        && context.foreground.has_stayed(visit)
}

/// Syncs on every signal until the connection ends, the login changes or the
/// app leaves the front.
async fn follow<R>(
    context: &Context<R>,
    mut notices: impl ServerNotices,
    generation: u32,
    visit: u32,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let set_listening = |is_listening| {
        let mut runs = runs(context);
        if runs.generation == generation {
            runs.is_listening = is_listening;
        }
    };
    set_listening(true);
    // What arrived before the connection was not signalled.
    let mut is_due = true;
    while is_wanted(context, generation, visit) {
        if is_due {
            // Signals that come meanwhile wait for the next turn.
            sync(context.clone(), false).await;
            is_due = false;
        }
        match timeout(TICK, notices.changed()).await {
            Err(_) => {}
            Ok(false) => break,
            Ok(true) => {
                gather(&mut notices).await;
                is_due = true;
            }
        }
    }
    set_listening(false);
}

/// Takes the signals that follow closely.
async fn gather(notices: &mut impl ServerNotices) {
    let until = Instant::now() + GATHER;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        if timeout(left, notices.changed()).await == Ok(false) {
            // Ended; syncing still follows.
            return;
        }
    }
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
    let is_undone = report.refused.is_some() && keeps_everything(context.platform.as_ref());
    if let Some(reason) = &report.refused {
        tracing::warn!(%reason, "the server refused a change");
    }
    if is_undone {
        // The change is gone from the screen as well, which only the user can
        // answer. The next ones are not held back.
        let code = match report.is_full {
            true => "server.change-full",
            false => "server.change-refused",
        };
        report_error(&context.weak, code);
        runs(context).note_success();
    } else if report.refused.is_some() {
        runs(context).note_failure();
    } else {
        runs(context).note_success();
    }
    let problem = match &report.refused {
        Some(_) if is_undone => "",
        Some(_) if report.is_full => "server.full",
        Some(_) => "server.refused",
        None => "",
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
/// server only while it answers; without `ask`, gives its last answer.
pub(super) async fn pending_devices<R>(context: &Context<R>, ask: bool) -> Vec<PendingDeviceItem>
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    if !available(context.platform.as_ref()) || !runs(context).may_run() {
        return Vec::new();
    }
    if !ask {
        return runs(context).pending.clone();
    }
    let (repositories, store) = (context.repositories.as_ref(), store(context));
    let (waiting, browsers) = tokio::join!(
        server_sync::pending_devices(repositories, &store),
        web_access::waiting_browsers(repositories, &store),
    );
    let mut devices = Vec::new();
    match waiting {
        Ok(waiting) => devices.extend(waiting.into_iter().map(|device| PendingDeviceItem {
            device_id: device.id.into(),
            device_name: device.device_name.into(),
            code: device.confirmation_code.into(),
            on_server: true,
            is_browser: false,
        })),
        Err(error) => tracing::debug!(%error, "could not ask for waiting devices"),
    }
    match browsers {
        Ok(browsers) => devices.extend(browsers.into_iter().map(|browser| PendingDeviceItem {
            device_id: browser.id.into(),
            device_name: browser.name.into(),
            code: browser.confirmation_code.into(),
            on_server: true,
            is_browser: true,
        })),
        Err(error) => tracing::debug!(%error, "could not ask for waiting browsers"),
    }
    runs(context).pending.clone_from(&devices);
    devices
}

/// Whether what waits as `id` is a browser.
fn is_browser<R>(context: &Context<R>, id: &str) -> bool {
    let runs = runs(context);
    runs.pending
        .iter()
        .any(|item| item.is_browser && item.device_id == id)
}

/// People asking to join the default user's projects on the server.
/// Without `ask`, the server's last answer.
pub(super) async fn member_requests<R>(
    context: &Context<R>,
    ask: bool,
) -> Vec<(ProjectId, MemberRequestView)>
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    if !available(context.platform.as_ref()) || !runs(context).may_run() {
        return Vec::new();
    }
    if !ask {
        return runs(context).requests.clone();
    }
    let requests = server_sharing::member_requests(context.repositories.as_ref(), &store(context))
        .await
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "could not ask who wants to join");
            Vec::new()
        });
    runs(context).requests.clone_from(&requests);
    requests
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

/// Logs in with the browser. `None` when the user closed the login page.
async fn log_in<R>(context: &Context<R>, url: &str) -> Result<Option<LoginOutcome>, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let repositories = context.repositories.as_ref();
    let platform = context.platform.as_ref();
    let redirect = platform.login_redirect();
    let name = super::device_name(platform);
    let mut login = server_sync::begin_login(repositories, url, &name, redirect).await?;
    let content = content_of(Some(login.hides_content()));
    post(&context.weak, move |settings| {
        settings.set_server_content(content);
    });
    let could_not_open = |error| {
        tracing::warn!(%error, "could not open the login page");
        report_error(&context.weak, "platform.failed");
    };
    if redirect.is_none() {
        if let Err(error) = platform.open_url(login.page()) {
            could_not_open(error);
        }
    } else {
        match platform.open_login(login.page()) {
            Ok(returns) => {
                if !wait_for_return(&mut login, returns).await {
                    return Ok(None);
                }
            }
            Err(error) => {
                could_not_open(error);
                return Ok(None);
            }
        }
    }
    server_sync::finish_login(repositories, &store(context), login)
        .await
        .map(Some)
}

/// Waits until the browser comes back with the answer to `login`. `false` when
/// the login page was closed. Other apps can send addresses too; those are
/// passed over.
async fn wait_for_return(login: &mut impl ServerLogin, mut returns: LoginReturns) -> bool {
    while let Some(address) = returns.next().await {
        if login.accept(&address) {
            return true;
        }
        tracing::warn!("an address reached the app that does not belong to this login");
    }
    false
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
                        // Closed by the user.
                        Ok(None) => {
                            super::refresh(&context).await;
                            return;
                        }
                        Ok(Some(LoginOutcome::Linked { new_keys })) => {
                            if let Some(setup) = new_keys {
                                // The recovery key is shown once, on the account page.
                                post(&context.weak, move |settings| {
                                    settings.set_signing_fingerprint(setup.fingerprint.into());
                                    settings.set_signing_recovery_code(setup.recovery_code.into());
                                    settings.set_selected_category(SettingsCategory::Account);
                                });
                            }
                        }
                        Ok(Some(LoginOutcome::WaitingForApproval)) => {}
                        Err(error) => {
                            show_problem(&context, error, "login failed");
                            super::refresh(&context).await;
                            return;
                        }
                    }
                    runs(&context).start_over();
                    post(&context.weak, |settings| {
                        settings.set_join_server(SharedString::new());
                    });
                    let repositories = context.repositories.as_ref();
                    account::load(&context.weak, &context.state, repositories).await;
                    sync(context, true).await;
                }
            });
            if let Some(earlier) = runs(&context).login.replace(task) {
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
            if keeps_everything(context.platform.as_ref()) {
                context.runtime.clone().spawn(async move {
                    let repositories = context.repositories.as_ref();
                    // Leaves the page, so this only returns when it did not work.
                    if let Err(error) = web_access::leave(repositories, &store(&context)).await {
                        report_error(&context.weak, ui_error(error).code());
                    }
                });
                return;
            }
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
                runs(&context).start_over();
                post(&context.weak, |settings| {
                    settings.set_server_ran(false);
                    settings.set_server_waiting_for_keys(false);
                    settings.set_server_calendars(ModelRc::default());
                    settings.set_server_calendar_link(SharedString::new());
                    settings.set_web_access(WebAccessState::Unavailable);
                    settings.set_server_logins(ModelRc::default());
                });
                super::update_unsent(&context).await;
                super::refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_open_server_account(move || {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                match server_sync::account_page(context.repositories.as_ref()).await {
                    Ok(page) => {
                        if let Err(error) = context.platform.open_url(&page) {
                            tracing::warn!(%error, "could not open the account page");
                            report_error(&context.weak, "platform.failed");
                        }
                    }
                    Err(error) => show_problem(&context, error, "no account page"),
                }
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
                let store = store(&context);
                let approved = match is_browser(&context, &id) {
                    true => web_access::approve_browser(repositories, &store, &id, &code).await,
                    false => server_sync::approve_device(repositories, &store, &id, &code).await,
                };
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
                let store = store(&context);
                let rejected = match is_browser(&context, &id) {
                    true => web_access::end(repositories, &store, &id).await,
                    false => server_sync::reject_device(repositories, &store, &id).await,
                };
                if let Err(error) = rejected {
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

    /// Answers to its own address only.
    struct Login;

    impl ServerLogin for Login {
        fn page(&self) -> &str {
            "https://sync.example/v1/auth/authorize"
        }

        fn hides_content(&self) -> bool {
            false
        }

        fn accept(&mut self, address: &str) -> bool {
            address == "mine"
        }
    }

    #[tokio::test]
    async fn a_login_waits_for_its_own_answer() {
        let (sender, returns) = LoginReturns::channel();
        sender.send("someone else's".into());
        sender.send("mine".into());
        assert!(wait_for_return(&mut Login, returns).await);

        let (sender, returns) = LoginReturns::channel();
        sender.send("someone else's".into());
        drop(sender);
        assert!(!wait_for_return(&mut Login, returns).await, "page closed");
    }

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
    fn signals_make_the_regular_check_rare_while_they_work() {
        let mut runs = ServerRuns::default();
        assert!(!runs.may_listen(), "a first run comes before");
        runs.note_success();
        assert!(runs.may_listen());
        assert!(!runs.is_quiet());
        runs.is_listening = true;
        assert!(runs.is_quiet());
        runs.synced_at = Instant::now().checked_sub(QUIET_INTERVAL);
        assert!(!runs.is_quiet());

        runs.note_success();
        runs.note_failure();
        assert!(!runs.is_quiet());
        assert!(!runs.may_listen());
    }

    #[test]
    fn another_login_starts_over() {
        let mut runs = ServerRuns::default();
        runs.note_success();
        runs.is_listening = true;
        let before = runs.generation;
        runs.start_over();
        assert_ne!(runs.generation, before);
        assert!(runs.may_run());
        assert!(!runs.may_listen() && !runs.is_quiet());
    }

    /// Signals at the given times after the start, then the end.
    struct Script {
        started: tokio::time::Instant,
        at: Vec<u64>,
    }

    impl ServerNotices for Script {
        async fn changed(&mut self) -> bool {
            let Some(next) = self.at.first() else {
                return false;
            };
            tokio::time::sleep_until(self.started + Duration::from_millis(*next)).await;
            self.at.remove(0);
            true
        }
    }

    #[tokio::test]
    async fn signals_close_together_lead_to_one_run() {
        let mut script = Script {
            started: tokio::time::Instant::now(),
            at: vec![0, 20, 40, 1500],
        };
        assert!(script.changed().await);
        gather(&mut script).await;
        assert_eq!(script.at, [1500]);
        assert!(script.changed().await);
        gather(&mut script).await;
        assert!(!script.changed().await);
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
