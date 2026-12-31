//! The page: the app's window on top of the browser's storage.

use std::sync::Arc;

use flequit_infrastructure_web::{Status, WebRepositories};
use flequit_platform::runtime::Handle;
use flequit_platform::{Platform, SystemTheme};
use flequit_ui::bindings::{Actions, Layout};
use flequit_ui::{
    AppViewModel, AppWindow, SettingsSaveFuture, SettingsStore, UserSettings, apply_system_theme,
    show_connection,
};
use slint::ComponentHandle;

/// The open page. Lives until the browser discards it.
pub struct Page {
    window: AppWindow,
    view_model: AppViewModel<WebRepositories>,
    repositories: Arc<WebRepositories>,
}

/// Settings last as long as the page: the browser keeps nothing.
struct Forgotten;

impl SettingsStore for Forgotten {
    fn save(&self, _settings: UserSettings) -> SettingsSaveFuture {
        Box::pin(async { Ok(()) })
    }
}

impl Page {
    /// Builds the window and starts reading. `language` is what the browser asks
    /// for; anything that is not translated is shown in English.
    ///
    /// The repositories have to hold what is on the server already
    /// ([`flequit_infrastructure_web::Link::load`]), and the link has to keep
    /// running from here on.
    pub fn open(
        repositories: WebRepositories,
        // dyn justified: what `flequit-platform` hands out, one per target.
        platform: Arc<dyn Platform>,
        runtime: Handle,
        language: &str,
    ) -> Result<Self, slint::PlatformError> {
        let window = AppWindow::new()?;
        let repositories = Arc::new(repositories);
        let settings = UserSettings {
            language: language.to_string(),
            ..UserSettings::default()
        };
        let view_model = AppViewModel::new_with_settings(
            Arc::clone(&repositories),
            platform,
            runtime.clone(),
            settings,
            Arc::new(Forgotten),
        );
        follow_window_events(&window);
        view_model.apply_capabilities(&window);
        view_model.apply_settings(&window);
        view_model.apply_project_colors(&window);
        view_model.bind(&window);
        view_model.load_initial(&window);

        let page = Self {
            window,
            view_model,
            repositories,
        };
        page.follow_connection(&runtime);
        Ok(page)
    }

    pub fn window(&self) -> &AppWindow {
        &self.window
    }

    /// To be called when the page may be about to close. Returns whether closing
    /// now would lose something: it takes a moment until a change is on the
    /// server.
    pub fn is_unsafe_to_leave(&self) -> bool {
        // A deleted task that still offers undo is not deleted on the server.
        let was_deleting = self.view_model.settle_pending_deletion(&self.window);
        was_deleting || self.repositories.status().borrow().has_unsent
    }

    /// Tries to reach the server now when it is out of reach, instead of waiting
    /// for the next try.
    pub fn reconnect(&self) {
        if !self.repositories.status().borrow().is_online {
            self.window.global::<Actions>().invoke_sync_folder_now();
        }
    }

    /// Shows for as long as the window lives whether the server is reachable.
    fn follow_connection(&self, runtime: &Handle) {
        let mut status = self.repositories.status();
        let weak = self.window.as_weak();
        runtime.spawn(async move {
            loop {
                let Status {
                    is_online,
                    has_unsent,
                } = *status.borrow_and_update();
                let posted = weak.upgrade_in_event_loop(move |window| {
                    show_connection(&window, is_online, has_unsent);
                });
                if posted.is_err() || status.changed().await.is_err() {
                    return;
                }
            }
        });
    }
}

/// Lets fingers scroll by dragging, as `flequit-app` does, and follows the
/// colour scheme of the browser.
fn follow_window_events(window: &AppWindow) {
    use slint::winit_030::winit::{event::WindowEvent, window::Theme};
    use slint::winit_030::{EventResult, WinitWindowAccessor};

    let window_weak = window.as_weak();
    window.window().on_winit_window_event(move |_, event| {
        let Some(window) = window_weak.upgrade() else {
            return EventResult::Propagate;
        };
        match event {
            WindowEvent::Touch(_) => window.global::<Layout>().set_touch_input(true),
            WindowEvent::MouseInput { .. } => window.global::<Layout>().set_touch_input(false),
            WindowEvent::ThemeChanged(theme) => apply_system_theme(
                &window,
                match theme {
                    Theme::Light => SystemTheme::Light,
                    Theme::Dark => SystemTheme::Dark,
                },
            ),
            _ => {}
        }
        EventResult::Propagate
    });
}
