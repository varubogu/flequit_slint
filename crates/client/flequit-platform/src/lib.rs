//! OS abstraction layer for Flequit.
//!
//! Flequit targets Windows, macOS, Linux, Android and iOS from a single
//! codebase. Every OS-dependent behaviour is expressed here as a
//! platform-independent interface, so that no other crate needs
//! `#[cfg(target_os = ...)]`.
//!
//! # Rules
//!
//! - `#[cfg(target_os = ...)]` appears only under [`platform`].
//!   CI enforces this via `./scripts/check-crate-deps.sh`.
//! - Unsupported features are reported through [`Capability`], not through
//!   errors at call time. Query first, hide the affordance if unavailable.
//! - All filesystem access starts from [`AppPaths`]. Never hardcode a path.
//!
//! # Examples
//!
//! ```no_run
//! use flequit_platform::{Capability, Platform};
//!
//! let platform = flequit_platform::current()?;
//! if platform.capabilities().has(Capability::SystemTray) {
//!     // show the "minimise to tray" setting
//! }
//! let db = platform.paths().database_file();
//! # Ok::<(), flequit_platform::PlatformError>(())
//! ```

pub mod capability;
pub mod error;
pub mod file_dialog;
pub mod folder_store;
pub mod lifecycle;
pub mod logging;
pub mod login;
pub mod notification;
pub mod paths;
pub mod platform;
pub mod runtime;
pub mod theme;
pub mod user_verification;

pub use capability::{Capabilities, Capability, FormFactor};
pub use error::{PlatformError, PlatformResult};
pub use file_dialog::{FileFilter, FileHandle};
pub use folder_store::{FolderEntry, FolderStore};
pub use lifecycle::{LifecycleEvent, LifecycleHub, LifecycleObserver};
pub use logging::{LogLineEmitter, SystemLogWriter};
pub use login::{LoginReturnSender, LoginReturns};
pub use notification::{
    NotificationId, NotificationRequest, PermissionState, ScheduledNotification,
};
pub use paths::AppPaths;
pub use theme::{SystemTheme, SystemThemeWatcher};
pub use user_verification::UserVerification;

use std::sync::Arc;

use chrono::{DateTime, Utc};

/// The platform-independent interface every backend implements.
///
/// Injected into ViewModels and infrastructure at startup rather than accessed
/// through a global, so tests can substitute a mock.
#[async_trait::async_trait]
pub trait Platform: Send + Sync {
    /// Features available on this platform and build.
    fn capabilities(&self) -> &Capabilities;

    /// Device class hint. Layout must still branch on window width.
    fn form_factor(&self) -> FormFactor;

    /// Application directories.
    fn paths(&self) -> &AppPaths;

    /// Returns the operating system's current colour scheme.
    fn system_theme(&self) -> PlatformResult<SystemTheme> {
        Err(PlatformError::Unsupported("system theme"))
    }

    /// Subscribes to operating-system colour scheme changes.
    fn subscribe_system_theme(&self) -> PlatformResult<Box<dyn SystemThemeWatcher>> {
        Err(PlatformError::Unsupported("system theme notifications"))
    }

    /// Reads a secret from the OS credential store; `None` when nothing is stored under `name`.
    ///
    /// Only where [`Capability::CredentialStore`] is supported. Even there the
    /// store can be unreachable at run time ([`PlatformError::CredentialStore`]);
    /// callers then go without the secret rather than fall back to a file.
    fn read_secret(&self, name: &str) -> PlatformResult<Option<Vec<u8>>> {
        let _ = name;
        Err(PlatformError::Unsupported("credential store"))
    }

    /// Stores `secret` under `name` in the OS credential store, replacing any previous value.
    fn write_secret(&self, name: &str, secret: &[u8]) -> PlatformResult<()> {
        let _ = (name, secret);
        Err(PlatformError::Unsupported("credential store"))
    }

    /// Removes the secret stored under `name`. Removing a missing secret succeeds.
    fn delete_secret(&self, name: &str) -> PlatformResult<()> {
        let _ = name;
        Err(PlatformError::Unsupported("credential store"))
    }

    /// Asks the system to check that the device's owner is there, and waits for
    /// the answer. The dialog shows `reason`, which has to be translated.
    ///
    /// Only where [`Capability::OsAuthentication`] is supported.
    async fn verify_user(&self, reason: &str) -> PlatformResult<UserVerification> {
        let _ = reason;
        Err(PlatformError::Unsupported("verifying the user"))
    }

    /// The IANA name of the system's timezone, such as `Asia/Tokyo`; `None`
    /// when the system does not tell.
    fn timezone_name(&self) -> Option<String> {
        iana_time_zone::get_timezone().ok()
    }

    /// Font families installed on the system, sorted and deduplicated.
    ///
    /// Enumerating them touches the filesystem, so callers must treat this as
    /// slow and run it off the UI thread.
    fn available_fonts(&self) -> PlatformResult<Vec<String>> {
        Err(PlatformError::Unsupported("font enumeration"))
    }

    /// Subscribes to OS lifecycle transitions for as long as `observer` lives.
    ///
    /// Only mobile platforms report these. Desktop returns
    /// [`PlatformError::Unsupported`]: a desktop process is not suspended or
    /// killed behind the user's back, so there is nothing to react to.
    fn subscribe_lifecycle(&self, observer: Arc<dyn LifecycleObserver>) -> PlatformResult<()> {
        let _ = observer;
        Err(PlatformError::Unsupported("lifecycle events"))
    }

    /// Current notification permission state.
    async fn notification_permission(&self) -> PlatformResult<PermissionState>;

    /// Asks the user for notification permission.
    ///
    /// Returns immediately with [`PermissionState::Granted`] on platforms that
    /// do not gate notifications.
    async fn request_notification_permission(&self) -> PlatformResult<PermissionState>;

    /// Shows a local notification.
    async fn notify(&self, request: NotificationRequest) -> PlatformResult<NotificationId>;

    /// Registers a notification for a future UTC timestamp.
    async fn schedule_notification(
        &self,
        request: NotificationRequest,
        scheduled_at: DateTime<Utc>,
    ) -> PlatformResult<NotificationId>;

    /// Makes `notifications` the scheduled ones, withdrawing any other.
    ///
    /// For backends where scheduled notifications outlive the process: tasks
    /// that changed elsewhere would otherwise still fire. The default only
    /// registers the given ones, and logs each that fails.
    async fn replace_scheduled_notifications(
        &self,
        notifications: Vec<ScheduledNotification>,
    ) -> PlatformResult<()> {
        for notification in notifications {
            let payload = notification.request.payload.clone();
            if let Err(error) = self
                .schedule_notification(notification.request, notification.scheduled_at)
                .await
            {
                tracing::warn!(%error, ?payload, "failed to schedule a notification");
            }
        }
        Ok(())
    }

    /// Cancels a previously scheduled notification.
    async fn cancel_notification(&self, id: &NotificationId) -> PlatformResult<()>;

    /// Opens a file picker.
    ///
    /// Returns `Ok(None)` when the user cancels.
    async fn pick_file(&self, filter: Option<FileFilter>) -> PlatformResult<Option<FileHandle>>;

    /// Opens a folder picker and returns the chosen directory.
    ///
    /// Only where [`Capability::FolderPicker`] is supported. The app keeps
    /// access to the folder after a restart. Where [`Self::folder_store`] is
    /// `Some`, the result is a reference for it and not a path in the file
    /// system. Returns `Ok(None)` when the user cancels.
    async fn pick_folder(&self) -> PlatformResult<Option<std::path::PathBuf>> {
        Err(PlatformError::Unsupported("folder picker"))
    }

    /// How to reach the files in picked folders where they have no path;
    /// `None` where [`Self::pick_folder`] returns real paths.
    fn folder_store(&self) -> Option<Arc<dyn FolderStore>> {
        None
    }

    /// What to call a picked folder in the UI. Never empty.
    fn folder_name(&self, folder: &std::path::Path) -> String {
        folder.to_string_lossy().into_owned()
    }

    /// Opens a save dialog.
    ///
    /// Returns `Ok(None)` when the user cancels.
    async fn save_file(&self, suggested_name: &str) -> PlatformResult<Option<FileHandle>>;

    /// Reads a file the user selected.
    async fn read_file(&self, handle: &FileHandle) -> PlatformResult<Vec<u8>>;

    /// Writes a file the user selected.
    async fn write_file(&self, handle: &FileHandle, contents: &[u8]) -> PlatformResult<()>;

    /// Whether something exists at `path`.
    ///
    /// Only where [`Capability::ArbitraryFilePath`] is supported.
    fn path_exists(&self, path: &std::path::Path) -> PlatformResult<bool> {
        let _ = path;
        Err(PlatformError::Unsupported("arbitrary file paths"))
    }

    /// Replaces the file at `path` in one step, so nobody reads it half
    /// written. The folder has to exist already.
    ///
    /// Only where [`Capability::ArbitraryFilePath`] is supported.
    fn replace_file(&self, path: &std::path::Path, contents: &[u8]) -> PlatformResult<()> {
        let _ = (path, contents);
        Err(PlatformError::Unsupported("arbitrary file paths"))
    }

    /// Puts `text` on the clipboard.
    ///
    /// Only where [`Capability::CopyButton`] is supported. Call it right after
    /// a click; a browser refuses otherwise ([`PlatformError::PermissionDenied`]).
    async fn copy_text(&self, text: &str) -> PlatformResult<()> {
        let _ = text;
        Err(PlatformError::Unsupported("copying text"))
    }

    /// Opens a URL in the default browser.
    fn open_url(&self, url: &str) -> PlatformResult<()>;

    /// The address a login page has to lead to so that [`Self::open_login`]
    /// gets the answer; `None` where the caller listens on a loopback address
    /// and opens the page with [`Self::open_url`].
    ///
    /// Only where [`Capability::BrowserLogin`] is supported.
    fn login_redirect(&self) -> Option<&'static str> {
        None
    }

    /// Opens a login page and returns the addresses it leads to. A login opened
    /// earlier ends.
    ///
    /// Only where [`Self::login_redirect`] is `Some`.
    fn open_login(&self, page: &str) -> PlatformResult<LoginReturns> {
        let _ = page;
        Err(PlatformError::Unsupported("coming back from a login page"))
    }

    /// What people know this device by, such as its model; `None` when the
    /// system does not tell.
    fn device_name(&self) -> Option<String> {
        None
    }

    /// Opens a path with the OS default application.
    fn open_path(&self, path: &std::path::Path) -> PlatformResult<()>;

    /// Removes a file permanently.
    ///
    /// Moves it to the OS trash when [`Capability::OsTrash`] is available,
    /// otherwise deletes it outright.
    fn delete_permanently(&self, path: &std::path::Path) -> PlatformResult<()>;
}

/// Builds the platform backend for the current target.
pub fn current() -> PlatformResult<Arc<dyn Platform>> {
    platform::build()
}
