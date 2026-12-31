use std::sync::Arc;

use flequit_platform::runtime::Handle;
use slint::ComponentHandle;

use super::font::FontCatalogue;
use super::model::{CalendarFeed, NoopSettingsStore, SettingsStore, UserSettings};
use super::worker::{SettingsQueue, SettingsUpdater};
use super::{datetime_format, font, mutations, navigation, publisher, reminder, timezone};
use crate::bindings::{AppWindow, TaskView};

/// Owns settings values and connects dialog actions to persistence.
pub struct SettingsViewModel {
    queue: SettingsQueue,
    fonts: FontCatalogue,
}

impl SettingsViewModel {
    pub fn new(settings: UserSettings, store: Arc<dyn SettingsStore>, runtime: Handle) -> Self {
        Self {
            queue: SettingsQueue::new(settings, store, runtime),
            fonts: FontCatalogue::default(),
        }
    }

    pub fn new_without_persistence(runtime: Handle) -> Self {
        Self::new(
            UserSettings::default(),
            Arc::new(NoopSettingsStore),
            runtime,
        )
    }

    pub(crate) fn new_for_test(runtime: Handle) -> Self {
        let settings = UserSettings {
            timezone: "UTC".to_string(),
            ..UserSettings::default()
        };
        Self::new(settings, Arc::new(NoopSettingsStore), runtime)
    }

    /// The saved search query and recent quick-add destinations.
    pub fn saved_search(&self) -> (String, Vec<String>) {
        let current = self.queue.current();
        (current.search_query, current.recent_add_targets)
    }

    pub(crate) fn app_lock(&self) -> bool {
        self.queue.current().app_lock
    }

    pub(crate) fn set_app_lock(&self, window: &AppWindow, is_on: bool) {
        self.queue
            .updater(window.as_weak())
            .update(|settings| settings.app_lock = is_on);
    }

    /// A handle that saves the search state without republishing settings.
    pub fn search_memory(&self, window: &AppWindow) -> SearchMemory {
        SearchMemory {
            updater: self.queue.updater(window.as_weak()),
        }
    }

    pub fn apply(&self, window: &AppWindow) {
        publisher::publish(window, &self.queue.current());
        // Seed the dropdowns so they list everything before the first keystroke.
        timezone::publish_matches(window, "");
        font::publish_matches(window, &self.fonts, "");
    }

    /// Records the families the platform reported and refreshes the dropdown.
    ///
    /// Called from the font-scan thread's UI-thread callback, so the list is
    /// empty until the scan finishes.
    pub fn set_available_fonts(&self, window: &AppWindow, families: Vec<String>) {
        self.fonts.replace(families);
        font::publish_matches(window, &self.fonts, "");
    }

    pub fn bind(&self, window: &AppWindow) {
        navigation::bind(window);
        timezone::bind(window);
        datetime_format::bind(window, &self.queue);
        reminder::bind(window, &self.queue);
        font::bind(window, &self.fonts);
        mutations::bind(window, &self.queue);
    }
}

/// Saves what the search box, the quick-add field and the task list's view
/// should reopen with.
#[derive(Clone)]
pub struct SearchMemory {
    updater: SettingsUpdater,
}

impl std::fmt::Debug for SearchMemory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SearchMemory")
            .finish_non_exhaustive()
    }
}

impl SearchMemory {
    pub fn remember(&self, query: String, recent_add_targets: Vec<String>) {
        self.updater.update_silently(move |settings| {
            settings.search_query = query;
            settings.recent_add_targets = recent_add_targets;
        });
    }

    pub fn remember_task_view(&self, view: TaskView) {
        self.updater.update_silently(move |settings| {
            settings.task_view = view;
        });
    }

    /// Projects set to sync only on "Sync now".
    pub fn manual_sync_projects(&self) -> Vec<String> {
        self.updater.current().manual_sync_projects
    }

    /// Shared folders of projects shared with other people, by project id.
    pub fn shared_project_folders(&self) -> std::collections::BTreeMap<String, String> {
        self.updater.current().shared_project_folders
    }

    /// Remembers (`Some`) or forgets (`None`) the shared folder of `project_id`.
    pub fn set_shared_project_folder(&self, project_id: String, folder: Option<String>) {
        self.updater.update_silently(move |settings| match folder {
            Some(folder) => {
                settings.shared_project_folders.insert(project_id, folder);
            }
            None => {
                settings.shared_project_folders.remove(&project_id);
            }
        });
    }

    /// The searches written to `.ics` files.
    pub fn calendar_feeds(&self) -> Vec<CalendarFeed> {
        self.updater.current().calendar_feeds
    }

    pub fn add_calendar_feed(&self, feed: CalendarFeed) {
        self.updater
            .update_silently(move |settings| settings.calendar_feeds.push(feed));
    }

    /// Makes the calendar `id` follow another query.
    pub fn set_calendar_feed_query(&self, id: &str, query: String) {
        self.updater.update_silently(|settings| {
            if let Some(feed) = settings
                .calendar_feeds
                .iter_mut()
                .find(|feed| feed.id == id)
            {
                feed.query = query;
            }
        });
    }

    pub fn remove_calendar_feed(&self, id: &str) {
        self.updater
            .update_silently(|settings| settings.calendar_feeds.retain(|feed| feed.id != id));
    }

    /// The timezone setting as stored (`system` or an IANA name).
    pub fn timezone(&self) -> String {
        self.updater.current().timezone
    }

    /// Sets whether `project_id` syncs only on "Sync now".
    pub fn set_manual_sync(&self, project_id: String, manual: bool) {
        self.updater.update_silently(move |settings| {
            settings.manual_sync_projects.retain(|id| *id != project_id);
            if manual {
                settings.manual_sync_projects.push(project_id);
            }
        });
    }
}
