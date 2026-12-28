//! Settings > Data sync > Calendar links: searches the sync server hands out as
//! calendars, even while the app is not running.
//!
//! The server alone keeps them. The list is fetched while the settings show it,
//! and a link is shown only when it is made: the server cannot show it again
//! (`docs/ja/develop/design/data/calendar-delivery.md`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::server_calendar_facades::{
    self as server_calendars, MAX_SERVER_CALENDARS, ServerCalendar,
    ServerCalendarProblem as Problem, ServerCalendarSettings,
};
use flequit_core::facades::server_sync_facades::ServerSyncError;
use flequit_platform::Platform;
use flequit_platform::runtime::Handle;
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};
use tokio::sync::oneshot;

use super::account::PlatformSecretStore;
use super::folder_sync::server_error;
use super::query::{current_query, ui_lang};
use super::{SharedState, report_error};
use crate::adapters::datetime::{DateTimeDisplaySettings, DisplayTimezone, format_due};
use crate::bindings::{
    Actions, AppWindow, ServerCalendarItem, ServerCalendarProblem, SettingsCategory, SettingsState,
};
use crate::viewmodels::search::stored_text;
use crate::viewmodels::settings::SearchMemory;

/// How often the list is brought up to date while it is shown.
const REFRESH_INTERVAL: Duration = Duration::from_secs(15);
/// How often to look whether it is shown.
const TICK: Duration = Duration::from_secs(1);

struct Context<R> {
    weak: Weak<AppWindow>,
    state: Arc<Mutex<SharedState>>,
    repositories: Arc<R>,
    platform: Arc<dyn Platform>,
    runtime: Handle,
    memory: SearchMemory,
    timezone: DisplayTimezone,
    /// Held while the list is fetched and shown, so an older answer never
    /// replaces a newer one.
    fetching: Arc<tokio::sync::Mutex<()>>,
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
            fetching: Arc::clone(&self.fetching),
        }
    }
}

impl<R> Context<R> {
    fn store(&self) -> PlatformSecretStore {
        PlatformSecretStore(Arc::clone(&self.platform))
    }

    /// The timezone of the settings by its name, for the server to use. `None`
    /// when the system's is wanted and the system does not tell which it is.
    fn timezone_name(&self) -> Option<String> {
        let stored = self.memory.timezone();
        match DisplayTimezone::named(&stored) {
            Some(_) => Some(stored),
            None => self
                .platform
                .timezone_name()
                .filter(|name| DisplayTimezone::named(name).is_some()),
        }
    }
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
        fetching: Arc::default(),
    };
    let actions = window.global::<Actions>();

    {
        let context = context.clone();
        actions.on_add_server_calendar(move |name| {
            let name = name.trim().to_string();
            let query = match current_query(&context.state) {
                Some(query) if !name.is_empty() => query,
                _ => return report_error(&context.weak, "input.validation-failed"),
            };
            let Some(timezone) = context.timezone_name() else {
                return report_error(&context.weak, "server.timezone-unknown");
            };
            change(&context, move |context: Context<R>| async move {
                let settings = ServerCalendarSettings {
                    name: name.clone(),
                    query,
                    timezone,
                };
                let repositories = context.repositories.as_ref();
                let link =
                    server_calendars::create(repositories, &context.store(), &settings).await?;
                show_link(&context, link, name);
                Ok(())
            });
        });
    }

    {
        let context = context.clone();
        actions.on_use_search_for_server_calendar(move |id| {
            let Some(query) = current_query(&context.state) else {
                return report_error(&context.weak, "input.validation-failed");
            };
            let Some(timezone) = context.timezone_name() else {
                return report_error(&context.weak, "server.timezone-unknown");
            };
            change(&context, move |context: Context<R>| async move {
                let repositories = context.repositories.as_ref();
                let store = context.store();
                server_calendars::use_query(repositories, &store, &id, query, timezone).await
            });
        });
    }

    {
        let context = context.clone();
        actions.on_rotate_server_calendar(move |id, name| {
            change(&context, move |context: Context<R>| async move {
                let repositories = context.repositories.as_ref();
                let link = server_calendars::rotate(repositories, &context.store(), &id).await?;
                show_link(&context, link, name.to_string());
                Ok(())
            });
        });
    }

    {
        let context = context.clone();
        actions.on_remove_server_calendar(move |id| {
            change(&context, move |context: Context<R>| async move {
                let repositories = context.repositories.as_ref();
                server_calendars::delete(repositories, &context.store(), &id).await
            });
        });
    }

    {
        let weak = context.weak.clone();
        actions.on_dismiss_server_calendar_link(move || {
            if let Some(window) = weak.upgrade() {
                let settings = window.global::<SettingsState>();
                settings.set_server_calendar_link("".into());
                settings.set_server_calendar_link_name("".into());
            }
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
            tracing::warn!(%error, "could not change a calendar link");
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
            .set_server_calendar_busy(is_busy);
    });
}

/// Whether the settings show the list. `None` once the window is gone.
async fn is_shown(weak: &Weak<AppWindow>) -> Option<bool> {
    let (answer, shown) = oneshot::channel();
    weak.upgrade_in_event_loop(move |window| {
        let settings = window.global::<SettingsState>();
        let _ = answer.send(
            settings.get_open()
                && settings.get_selected_category() == SettingsCategory::DataSync
                && !settings.get_server_url().is_empty()
                && !settings.get_server_waiting(),
        );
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
    match server_calendars::calendars(repositories, &context.store()).await {
        Ok(calendars) => publish(context, calendars),
        // The sync shows what is wrong with the server.
        Err(error) => tracing::info!(%error, "could not fetch the calendar links"),
    }
}

/// Shows a new link. It is a secret, so it goes nowhere but the screen.
fn show_link<R>(context: &Context<R>, link: String, name: String) {
    let _ = context.weak.upgrade_in_event_loop(move |window| {
        let settings = window.global::<SettingsState>();
        settings.set_server_calendar_link(link.into());
        settings.set_server_calendar_link_name(name.into());
    });
}

fn fetched_at(at: Option<DateTime<Utc>>, display: &DateTimeDisplaySettings) -> String {
    at.map(|at| format_due(&at, display)).unwrap_or_default()
}

fn problem_of(calendar: &ServerCalendar) -> ServerCalendarProblem {
    match calendar.problem {
        None => ServerCalendarProblem::None,
        Some(Problem::Condition) => ServerCalendarProblem::Condition,
        Some(Problem::NotReady) => ServerCalendarProblem::NotReady,
        Some(Problem::NoProjects) => ServerCalendarProblem::NoProjects,
        Some(Problem::Sealed) => ServerCalendarProblem::Sealed,
        Some(Problem::Incomplete) => ServerCalendarProblem::Incomplete,
        Some(Problem::Unknown) => ServerCalendarProblem::Unknown,
    }
}

fn publish<R>(context: &Context<R>, calendars: Vec<ServerCalendar>) {
    let state = Arc::clone(&context.state);
    let stored = context.memory.timezone();
    let display = DateTimeDisplaySettings {
        timezone: if stored.is_empty() {
            context.timezone
        } else {
            DisplayTimezone::from_setting(&stored)
        },
        format: String::new(),
    };
    let _ = context.weak.upgrade_in_event_loop(move |window| {
        let lang = ui_lang(&window);
        let is_full = calendars.len() >= MAX_SERVER_CALENDARS;
        let items: Vec<ServerCalendarItem> = {
            let state = state.lock().expect("shared state poisoned");
            calendars
                .into_iter()
                .map(|calendar| ServerCalendarItem {
                    problem: problem_of(&calendar),
                    last_fetched: fetched_at(calendar.last_fetched_at, &display).into(),
                    query: stored_text(&calendar.settings.query, &state.search_index, lang).into(),
                    id: calendar.id.into(),
                    name: calendar.settings.name.into(),
                })
                .collect()
        };
        let settings = window.global::<SettingsState>();
        settings.set_server_calendars_full(is_full);
        // Replacing the rows would take the focus from a button in one.
        if !settings
            .get_server_calendars()
            .iter()
            .eq(items.iter().cloned())
        {
            settings.set_server_calendars(ModelRc::new(VecModel::from(items)));
        }
    });
}
