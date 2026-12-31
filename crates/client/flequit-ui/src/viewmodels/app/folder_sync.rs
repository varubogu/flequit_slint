//! Settings > Data sync and Settings > Account: the sync folder, device
//! approval and revocation, and changes held back because they could not be
//! verified.
//!
//! Folder sync runs on start, every 30 seconds while a folder is set, and on
//! "Sync now". Every 3 seconds the projects with changes not yet written to a
//! folder are marked in the sidebar, and an immediate project among them is
//! sent right away. The sync server also signals changes (see [`server`]); while
//! it does, the 30-second runs leave it alone. Projects set to manual sync only
//! on "Sync now". A sync that merged changes reloads the task list and the
//! account. Coming back to the foreground on a phone syncs at once. Shared folders (projects shared with other people) and the sync
//! server sync along with the sync folder.
//!
//! Design: `docs/ja/develop/design/data/folder-sync.md`

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod foreground;
mod server;
mod sharing;

pub(super) use server::ui_error as server_error;

use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::{account_facades, project_sharing_facades, server_sync_facades};
use flequit_model::types::id_types::{DeviceId, ProjectId, UserId};
use flequit_platform::runtime::Handle;
use flequit_platform::{Capability, Platform};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use super::account::PlatformSecretStore;
use super::{SharedState, account, reload_projects, report_error};
use crate::adapters::datetime::DisplayTimezone;
use crate::bindings::{
    Actions, AppWindow, DeviceKeyItem, FolderUserItem, PendingDeviceItem, QuarantineItem,
    SettingsState, SyncProjectItem,
};
use crate::error::UiError;
use crate::viewmodels::settings::SearchMemory;
use foreground::Foreground;

/// How often the sync folder is checked while one is set.
const SYNC_INTERVAL: Duration = Duration::from_secs(30);
/// How often unsent changes are looked for (and immediate ones sent).
const UNSENT_INTERVAL: Duration = Duration::from_secs(3);

/// Everything the handlers need, cloned into each of them.
struct Context<R> {
    weak: Weak<AppWindow>,
    state: Arc<Mutex<SharedState>>,
    repositories: Arc<R>,
    platform: Arc<dyn Platform>,
    runtime: Handle,
    memory: SearchMemory,
    timezone: DisplayTimezone,
    /// Serialises syncs: the timer and "Sync now" must not overlap.
    running: Arc<tokio::sync::Mutex<()>>,
    server: server::SharedRuns,
    foreground: Arc<Foreground>,
}

impl<R> Clone for Context<R> {
    fn clone(&self) -> Self {
        Self {
            weak: self.weak.clone(),
            state: Arc::clone(&self.state),
            repositories: Arc::clone(&self.repositories),
            platform: Arc::clone(&self.platform),
            runtime: self.runtime.clone(),
            memory: self.memory.clone(),
            timezone: self.timezone,
            running: Arc::clone(&self.running),
            server: Arc::clone(&self.server),
            foreground: Arc::clone(&self.foreground),
        }
    }
}

fn available(platform: &dyn Platform) -> bool {
    let caps = platform.capabilities();
    caps.has(Capability::FolderPicker) && caps.has(Capability::CredentialStore)
}

fn device_name(platform: &dyn Platform) -> String {
    platform
        .device_name()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "Flequit".to_string())
}

pub(super) fn bind<R>(
    window: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    repositories: &Arc<R>,
    platform: &Arc<dyn Platform>,
    runtime: &Handle,
    memory: SearchMemory,
    timezone: DisplayTimezone,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let context = Context {
        weak: window.as_weak(),
        state: Arc::clone(state),
        repositories: Arc::clone(repositories),
        platform: Arc::clone(platform),
        runtime: runtime.clone(),
        memory,
        timezone,
        running: Arc::new(tokio::sync::Mutex::new(())),
        server: Default::default(),
        foreground: Foreground::follow(platform.as_ref()),
    };
    let actions = window.global::<Actions>();

    {
        let context = context.clone();
        actions.on_choose_sync_folder(move || {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                let picked = match context.platform.pick_folder().await {
                    Ok(Some(folder)) => folder,
                    Ok(None) => return,
                    Err(error) => {
                        tracing::warn!(%error, "could not open the folder picker");
                        report_error(&context.weak, "platform.unavailable");
                        return;
                    }
                };
                let candidates =
                    account_facades::folder_users(context.repositories.as_ref(), &picked).await;
                let candidates = match candidates {
                    Ok(candidates) => candidates,
                    Err(error) => return fail(&context, error, "failed to read the sync folder"),
                };
                // Users already registered here are not offered again.
                let mine = registered_users(context.repositories.as_ref()).await;
                let items: Vec<FolderUserItem> = candidates
                    .into_iter()
                    .filter(|user| !mine.contains(&user.user_id))
                    .map(|user| FolderUserItem {
                        user_id: user.user_id.to_string().into(),
                        display_name: user.display_name.into(),
                        fingerprint: user.fingerprint.into(),
                    })
                    .collect();
                let name = context.platform.folder_name(&picked);
                let path: SharedString = picked.to_string_lossy().as_ref().into();
                post(&context.weak, move |settings| {
                    settings.set_folder_choice(path);
                    settings.set_folder_choice_name(name.into());
                    settings.set_folder_candidates(ModelRc::new(VecModel::from(items)));
                });
            });
        });
    }

    {
        let context = context.clone();
        actions.on_use_folder_as_mine(move || {
            let context = context.clone();
            let folder = PathBuf::from(
                context
                    .weak
                    .upgrade()
                    .map(|window| {
                        window
                            .global::<SettingsState>()
                            .get_folder_choice()
                            .to_string()
                    })
                    .unwrap_or_default(),
            );
            context.runtime.clone().spawn(async move {
                let repositories = context.repositories.as_ref();
                // Folder sync signs every change, so the keys come first.
                let status = account_facades::signing_status(repositories).await;
                if matches!(status, Ok(ref status) if status.fingerprint.is_none()) {
                    let store = PlatformSecretStore(Arc::clone(&context.platform));
                    match account_facades::set_up_signing(repositories, &store).await {
                        Ok(setup) => {
                            let fingerprint = setup.fingerprint;
                            let code = setup.recovery_code;
                            post(&context.weak, move |settings| {
                                settings.set_signing_fingerprint(fingerprint.into());
                                settings.set_signing_recovery_code(code.into());
                            });
                        }
                        Err(error) => return fail(&context, error, "failed to make signing keys"),
                    }
                }
                if let Err(error) =
                    account_facades::set_sync_folder(repositories, Some(folder)).await
                {
                    return fail(&context, error, "failed to set the sync folder");
                }
                clear_choice(&context.weak);
                sync(context, true).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_join_folder_user(move |user_id| {
            let context = context.clone();
            let Ok(user_id) = UserId::try_from_str(&user_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            let folder = PathBuf::from(
                context
                    .weak
                    .upgrade()
                    .map(|window| {
                        window
                            .global::<SettingsState>()
                            .get_folder_choice()
                            .to_string()
                    })
                    .unwrap_or_default(),
            );
            context.runtime.clone().spawn(async move {
                let store = PlatformSecretStore(Arc::clone(&context.platform));
                let joined = account_facades::join_folder_user(
                    context.repositories.as_ref(),
                    &store,
                    folder,
                    &user_id,
                    &device_name(context.platform.as_ref()),
                )
                .await;
                if let Err(error) = joined {
                    return fail(&context, error, "failed to join the sync folder");
                }
                clear_choice(&context.weak);
                account::load(&context.weak, &context.state, context.repositories.as_ref()).await;
                sync(context, true).await;
            });
        });
    }

    {
        let weak = context.weak.clone();
        actions.on_cancel_folder_choice(move || clear_choice(&weak));
    }

    {
        let context = context.clone();
        actions.on_clear_sync_folder(move || {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                if let Err(error) =
                    account_facades::set_sync_folder(context.repositories.as_ref(), None).await
                {
                    return fail(&context, error, "failed to clear the sync folder");
                }
                refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_sync_folder_now(move || {
            let context = context.clone();
            context.runtime.clone().spawn(sync(context, true));
        });
    }

    {
        let context = context.clone();
        actions.on_set_project_manual_sync(move |project_id, manual| {
            context
                .memory
                .set_manual_sync(project_id.to_string(), manual);
            let context = context.clone();
            context
                .runtime
                .clone()
                .spawn(async move { refresh(&context).await });
        });
    }

    {
        let context = context.clone();
        actions.on_approve_device(move |device_id| {
            let context = context.clone();
            let Ok(device_id) = DeviceId::try_from_str(&device_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                if let Err(error) =
                    account_facades::approve_device(context.repositories.as_ref(), &device_id).await
                {
                    return fail(&context, error, "failed to approve a device");
                }
                sync(context, true).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_reject_device(move |device_id| {
            let context = context.clone();
            let Ok(device_id) = DeviceId::try_from_str(&device_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                if let Err(error) =
                    account_facades::reject_device(context.repositories.as_ref(), &device_id).await
                {
                    return fail(&context, error, "failed to reject a device");
                }
                refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_approve_with_recovery(move |code| {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                match server::approve_with_recovery(&context, code.as_str()).await {
                    Ok(true) => return sync(context, true).await,
                    // Not joining on a server: the device waits in the folder.
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(%error, "failed to approve with the recovery key");
                        return report_error(&context.weak, error.code());
                    }
                }
                if let Err(error) = account_facades::approve_with_recovery(
                    context.repositories.as_ref(),
                    code.as_str(),
                )
                .await
                {
                    return fail(&context, error, "failed to approve with the recovery key");
                }
                sync(context, true).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_revoke_device_key(move |key_id| {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                if let Err(error) =
                    account_facades::revoke_device(context.repositories.as_ref(), key_id.as_str())
                        .await
                {
                    return fail(&context, error, "failed to revoke a key");
                }
                sync(context, true).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_discard_quarantined(move || {
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                if let Err(error) =
                    account_facades::discard_quarantined_changes(context.repositories.as_ref())
                {
                    return fail(&context, error, "failed to discard held-back changes");
                }
                refresh(&context).await;
            });
        });
    }

    sharing::bind(&context, &actions);
    server::bind(&context, &actions);

    if server::available(context.platform.as_ref()) {
        context.runtime.spawn(server::listen(context.clone()));
    }
    if available(context.platform.as_ref()) || server::available(context.platform.as_ref()) {
        let context = context.clone();
        context.runtime.clone().spawn(async move {
            let mut waited = SYNC_INTERVAL;
            let mut visits = context.foreground.visits();
            loop {
                let latest = context.foreground.visits();
                if visits != latest {
                    // Back in front after a while without a network.
                    visits = latest;
                    waited = SYNC_INTERVAL;
                    server::retry_now(&context);
                }
                if waited >= SYNC_INTERVAL {
                    let ask_server = !server::is_quiet(&context);
                    run(&context, false, ask_server).await;
                    waited = Duration::ZERO;
                } else {
                    let has_work = update_unsent(&context).await || server::is_retry_due(&context);
                    if has_work {
                        sync(context.clone(), false).await;
                    }
                }
                flequit_platform::runtime::sleep(UNSENT_INTERVAL).await;
                waited += UNSENT_INTERVAL;
                if context.weak.upgrade_in_event_loop(|_| {}).is_err() {
                    break;
                }
            }
        });
    }
}

fn manual_projects<R>(context: &Context<R>) -> HashSet<ProjectId> {
    context
        .memory
        .manual_sync_projects()
        .iter()
        .filter_map(|id| ProjectId::try_from_str(id).ok())
        .collect()
}

/// Looks for projects with changes not yet written to a folder or sent to the
/// server and marks them in the sidebar. Returns whether some of them should be
/// sent right away.
async fn update_unsent<R>(context: &Context<R>) -> bool
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let shared = sharing::shared_folders(context);
    let in_folders =
        project_sharing_facades::unsent_projects(context.repositories.as_ref(), &shared)
            .await
            .unwrap_or_default();
    let for_server = server::unsent(context).await;
    let ids: HashSet<String> = in_folders
        .union(&for_server)
        .map(ToString::to_string)
        .collect();
    let changed = {
        let mut state = context.state.lock().expect("shared state poisoned");
        let changed = state.unsent_projects != ids;
        state.unsent_projects = ids;
        changed
    };
    if changed {
        let state = Arc::clone(&context.state);
        let posted = context
            .weak
            .upgrade_in_event_loop(move |window| super::refresh_projects(&window, &state));
        if let Err(error) = posted {
            tracing::error!(%error, "could not mark unsent projects");
        }
    }
    let manual = manual_projects(context);
    let is_immediate = |ids: HashSet<ProjectId>| ids.iter().any(|id| !manual.contains(id));
    is_immediate(in_folders) || (server::may_send(context) && is_immediate(for_server))
}

async fn registered_users<R>(repositories: &R) -> HashSet<UserId>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    account_facades::list_registered_users(repositories)
        .await
        .map(|users| {
            users
                .into_iter()
                .map(|user| user.registration.user_id)
                .collect()
        })
        .unwrap_or_default()
}

fn post(weak: &Weak<AppWindow>, update: impl FnOnce(&SettingsState<'_>) + Send + 'static) {
    let posted =
        weak.upgrade_in_event_loop(move |window| update(&window.global::<SettingsState>()));
    if let Err(error) = posted {
        tracing::error!(%error, "could not publish the sync folder state");
    }
}

fn clear_choice(weak: &Weak<AppWindow>) {
    post(weak, |settings| {
        settings.set_folder_choice(SharedString::new());
        settings.set_folder_candidates(ModelRc::default());
    });
}

fn fail<R>(
    context: &Context<R>,
    error: flequit_types::errors::service_error::ServiceError,
    what: &'static str,
) {
    let ui_error = UiError::from(error);
    tracing::error!(%ui_error, "{what}");
    report_error(&context.weak, ui_error.code());
}

/// Syncs with the folder when one is set, then republishes everything.
/// `manual_run` is "Sync now": it also syncs the projects set to manual.
async fn sync<R>(context: Context<R>, manual_run: bool)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    run(&context, manual_run, true).await;
}

/// [`sync`], without the server unless `ask_server`.
async fn run<R>(context: &Context<R>, manual_run: bool, ask_server: bool)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let _running = context.running.lock().await;
    let repositories = context.repositories.as_ref();
    let manual = manual_projects(context);
    let mut reload = false;
    let folder_set = matches!(
        account_facades::folder_sync_status(repositories).await,
        Ok(ref status) if status.folder.is_some()
    );
    if folder_set {
        post(&context.weak, |settings| {
            settings.set_sync_folder_busy(true)
        });
        let report = account_facades::sync_folder_now(repositories, &manual, manual_run).await;
        let counts = report.as_ref().ok().map(|report| {
            (
                report.applied_changes as i32,
                report.quarantined_changes as i32,
                report.interrupted,
            )
        });
        if let Err(error) = &report {
            tracing::warn!(%error, "folder sync failed");
        }
        post(&context.weak, move |settings| {
            settings.set_sync_folder_busy(false);
            if let Some((applied, held, interrupted)) = counts {
                settings.set_sync_folder_ran(true);
                settings.set_sync_folder_applied(applied);
                settings.set_sync_folder_held(held);
                settings.set_sync_folder_interrupted(interrupted);
            }
        });
        if let Ok(report) = report {
            reload = !report.rebuilt_projects.is_empty() || report.user_rebuilt;
            // A just-approved device starts signing once its key is accepted.
            account::activate_signing(&context.weak, repositories, &context.platform).await;
        } else if let Err(error) = report
            && manual_run
        {
            fail(context, error, "folder sync failed");
        }
    }
    let (shared_rebuilt, _, _) = sharing::sync_shared_folders(context, &manual, manual_run).await;
    let server_rebuilt = ask_server && server::sync_server(context, &manual, manual_run).await;
    if reload || shared_rebuilt || server_rebuilt {
        reload_projects(
            &context.weak,
            &context.state,
            &context.repositories,
            context.timezone,
        )
        .await;
        account::load(&context.weak, &context.state, repositories).await;
    }
    update_unsent(context).await;
    refresh_with(context, ask_server).await;
}

/// Reads the sync folder state, approvals, keys, held-back changes and the
/// projects list, and publishes them.
async fn refresh<R>(context: &Context<R>)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    refresh_with(context, true).await;
}

/// [`refresh`]. Unless `ask_server`, what the server said last is shown again.
async fn refresh_with<R>(context: &Context<R>, ask_server: bool)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let repositories = context.repositories.as_ref();
    let status = account_facades::folder_sync_status(repositories)
        .await
        .unwrap_or_default();
    let folder_name = status
        .folder
        .as_ref()
        .map(|folder| context.platform.folder_name(Path::new(folder)))
        .unwrap_or_default();
    let mut pending: Vec<PendingDeviceItem> = account_facades::pending_devices(repositories)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|device| PendingDeviceItem {
            device_id: device.device_id.to_string().into(),
            device_name: device.device_name.into(),
            code: device.confirmation_code.into(),
            on_server: false,
            is_browser: false,
        })
        .collect();
    pending.extend(server::pending_devices(context, ask_server).await);
    let server_code = server::refresh(context).await;
    let keys: Vec<DeviceKeyItem> = account_facades::device_keys(repositories)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|key| DeviceKeyItem {
            key_id: key.key_id.into(),
            fingerprint: key.fingerprint.into(),
            role: key.role.into(),
            revoked: key.revoked,
            this_device: key.this_device,
        })
        .collect();
    let quarantined: Vec<QuarantineItem> = account_facades::quarantined_changes(repositories)
        .unwrap_or_default()
        .into_iter()
        .map(|item| QuarantineItem {
            document: item.document.into(),
            reason: item.reason.into(),
        })
        .collect();
    let manual: HashSet<String> = context.memory.manual_sync_projects().into_iter().collect();
    let is_on_server = server_sync_facades::status(repositories)
        .await
        .is_ok_and(|status| status.url.is_some());
    let projects: Vec<SyncProjectItem> = if status.folder.is_some() || is_on_server {
        account_facades::sync_folder_projects(repositories)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(id, name)| SyncProjectItem {
                manual: manual.contains(&id.to_string()),
                project_id: id.to_string().into(),
                name: name.into(),
            })
            .collect()
    } else {
        Vec::new()
    };
    post(&context.weak, move |settings| {
        settings.set_sync_folder(folder_name.into());
        settings.set_awaiting_approval(status.awaiting_approval || server_code.is_some());
        settings.set_my_confirmation_code(
            server_code
                .or(status.confirmation_code)
                .unwrap_or_default()
                .into(),
        );
        settings.set_pending_devices(ModelRc::new(VecModel::from(pending)));
        settings.set_device_keys(ModelRc::new(VecModel::from(keys)));
        settings.set_quarantined_changes(ModelRc::new(VecModel::from(quarantined)));
        settings.set_sync_projects(ModelRc::new(VecModel::from(projects)));
    });
    sharing::refresh_with(context, ask_server).await;
}
