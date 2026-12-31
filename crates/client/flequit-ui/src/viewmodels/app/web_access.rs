//! Settings > Data sync > Use on the web, and what is logged in to the server.
//!
//! The server alone knows both, so they are fetched while the settings show
//! them (`docs/ja/develop/design/data/web-app.md`). Browsers waiting for
//! approval are listed with the devices (see `folder_sync::server`).

use std::sync::Arc;
use std::time::Duration;

use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::server_sync_facades::ServerSyncError;
use flequit_core::facades::web_access_facades::{self as web_access, ServerSession, WebAccess};
use flequit_platform::Platform;
use flequit_platform::runtime::Handle;
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};
use tokio::sync::oneshot;

use super::account::PlatformSecretStore;
use super::folder_sync::server_error;
use super::report_error;
use crate::adapters::datetime::{DateTimeDisplaySettings, DisplayTimezone, format_due};
use crate::bindings::{
    Actions, AppWindow, ServerLoginItem, SettingsCategory, SettingsState, WebAccessState,
};
use crate::viewmodels::settings::SearchMemory;

/// How often this is brought up to date while it is shown.
const REFRESH_INTERVAL: Duration = Duration::from_secs(15);
/// How often to look whether it is shown.
const TICK: Duration = Duration::from_secs(1);

struct Context<R> {
    weak: Weak<AppWindow>,
    repositories: Arc<R>,
    platform: Arc<dyn Platform>, // dyn justified: chosen at start, as everywhere in the UI
    runtime: Handle,
    memory: SearchMemory,
    timezone: DisplayTimezone,
    /// Held while asking and showing, so an older answer never replaces a newer
    /// one.
    fetching: Arc<tokio::sync::Mutex<()>>,
}

impl<R> Clone for Context<R> {
    fn clone(&self) -> Self {
        Self {
            weak: self.weak.clone(),
            repositories: Arc::clone(&self.repositories),
            platform: Arc::clone(&self.platform),
            runtime: self.runtime.clone(),
            memory: self.memory.clone(),
            timezone: self.timezone,
            fetching: Arc::clone(&self.fetching),
        }
    }
}

impl<R> Context<R> {
    fn store(&self) -> PlatformSecretStore {
        PlatformSecretStore(Arc::clone(&self.platform))
    }
}

pub(super) fn bind<R>(
    window: &AppWindow,
    repositories: &Arc<R>,
    platform: &Arc<dyn Platform>, // dyn justified: see `Context`
    runtime: &Handle,
    memory: SearchMemory,
    timezone: DisplayTimezone,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let context = Context {
        weak: window.as_weak(),
        repositories: Arc::clone(repositories),
        platform: Arc::clone(platform),
        runtime: runtime.clone(),
        memory,
        timezone,
        fetching: Arc::default(),
    };
    let actions = window.global::<Actions>();

    {
        let context = context.clone();
        actions.on_turn_on_web_access(move || {
            change(&context, |context: Context<R>| async move {
                web_access::turn_on(context.repositories.as_ref(), &context.store()).await
            });
        });
    }

    {
        let context = context.clone();
        actions.on_turn_off_web_access(move || {
            change(&context, |context: Context<R>| async move {
                web_access::turn_off(context.repositories.as_ref(), &context.store()).await
            });
        });
    }

    {
        let context = context.clone();
        actions.on_end_server_login(move |id| {
            change(&context, move |context: Context<R>| async move {
                web_access::end(context.repositories.as_ref(), &context.store(), &id).await
            });
        });
    }

    context.runtime.clone().spawn(async move {
        loop {
            match is_shown(&context.weak).await {
                None => break,
                Some(false) => flequit_platform::runtime::sleep(TICK).await,
                Some(true) => {
                    refresh(&context).await;
                    flequit_platform::runtime::sleep(REFRESH_INTERVAL).await;
                }
            }
        }
    });
}

/// Runs `action` and shows what the server has afterwards.
fn change<R, F, Fut>(context: &Context<R>, action: F)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
    F: FnOnce(Context<R>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), ServerSyncError>> + Send,
{
    let context = context.clone();
    set_busy(&context.weak, true);
    context.runtime.clone().spawn(async move {
        if let Err(error) = action(context.clone()).await {
            tracing::warn!(%error, "could not change what may use the server");
            report_error(&context.weak, server_error(error).code());
        }
        refresh(&context).await;
        set_busy(&context.weak, false);
    });
}

fn set_busy(weak: &Weak<AppWindow>, is_busy: bool) {
    let _ = weak.upgrade_in_event_loop(move |window| {
        window
            .global::<SettingsState>()
            .set_web_access_busy(is_busy);
    });
}

/// Whether the settings show any of this. `None` once the window is gone.
async fn is_shown(weak: &Weak<AppWindow>) -> Option<bool> {
    let (answer, shown) = oneshot::channel();
    weak.upgrade_in_event_loop(move |window| {
        let settings = window.global::<SettingsState>();
        let is_category = matches!(
            settings.get_selected_category(),
            SettingsCategory::DataSync | SettingsCategory::Account
        );
        let is_logged_in = !settings.get_server_url().is_empty() && !settings.get_server_waiting();
        let _ = answer.send(settings.get_open() && is_category && is_logged_in);
    })
    .ok()?;
    shown.await.ok()
}

async fn refresh<R>(context: &Context<R>)
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let _fetching = context.fetching.lock().await;
    let repositories = context.repositories.as_ref();
    let store = context.store();
    // The sync shows what is wrong with the server.
    match web_access::access(repositories, &store).await {
        Ok(access) => {
            let access = match access {
                WebAccess::Unavailable => WebAccessState::Unavailable,
                WebAccess::Off => WebAccessState::Off,
                WebAccess::On => WebAccessState::On,
                WebAccess::OnlyWeb => WebAccessState::OnlyWeb,
            };
            let _ = context.weak.upgrade_in_event_loop(move |window| {
                let settings = window.global::<SettingsState>();
                settings.set_web_access(access);
                let server = settings.get_server_url();
                settings.set_web_address(format!("{}/app/", server.trim_end_matches('/')).into());
            });
        }
        Err(error) => tracing::info!(%error, "could not ask about the use on the web"),
    }
    match web_access::sessions(repositories, &store).await {
        Ok(sessions) => publish(context, sessions),
        Err(error) => tracing::info!(%error, "could not ask what is logged in"),
    }
}

fn publish<R>(context: &Context<R>, sessions: Vec<ServerSession>) {
    let stored = context.memory.timezone();
    let display = DateTimeDisplaySettings {
        timezone: if stored.is_empty() {
            context.timezone
        } else {
            DisplayTimezone::from_setting(&stored)
        },
        format: String::new(),
    };
    let items: Vec<ServerLoginItem> = sessions
        .into_iter()
        .map(|session| ServerLoginItem {
            id: session.id.into(),
            name: session.name.into(),
            is_browser: session.is_browser,
            is_current: session.is_current,
            last_used: session
                .last_used_at
                .map(|at| format_due(&at, &display))
                .unwrap_or_default()
                .into(),
        })
        .collect();
    let _ = context.weak.upgrade_in_event_loop(move |window| {
        let settings = window.global::<SettingsState>();
        // Replacing the rows would take the focus from a button in one.
        if !settings
            .get_server_logins()
            .iter()
            .eq(items.iter().cloned())
        {
            settings.set_server_logins(ModelRc::new(VecModel::from(items)));
        }
    });
}
