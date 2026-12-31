//! Windows / macOS / Linux backend.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};

use super::user_verification;
use crate::{
    AppPaths, Capabilities, Capability, FileFilter, FileHandle, FormFactor, NotificationId,
    NotificationRequest, PermissionState, Platform, PlatformError, PlatformResult, SystemTheme,
    SystemThemeWatcher, UserVerification,
};

/// Writes beside `path` first and renames over it, which is one step.
fn replace_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // Short and independent of the name, which may already be as long as allowed.
    let mut hasher = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(name, &mut hasher);
    let temp = path.with_file_name(format!(
        ".flequit-{:016x}.tmp",
        std::hash::Hasher::finish(&hasher)
    ));
    let written = std::fs::write(&temp, contents).and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        // Best effort: the reason the write failed is what matters.
        let _ = std::fs::remove_file(&temp);
    }
    written
}

struct DesktopThemeWatcher {
    watcher: dark_light::Watcher,
}

impl SystemThemeWatcher for DesktopThemeWatcher {
    fn try_recv(&self) -> PlatformResult<Option<SystemTheme>> {
        match self.watcher.try_recv() {
            Ok(mode) => Ok(Some(system_theme(mode))),
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(PlatformError::Io {
                path: None,
                source: std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "system theme watcher disconnected",
                ),
            }),
        }
    }
}

fn system_theme(mode: dark_light::Mode) -> SystemTheme {
    match mode {
        dark_light::Mode::Light => SystemTheme::Light,
        dark_light::Mode::Dark => SystemTheme::Dark,
        dark_light::Mode::Unspecified => SystemTheme::Unspecified,
    }
}

pub struct DesktopPlatform {
    capabilities: Capabilities,
    paths: AppPaths,
    scheduled_notifications: Mutex<HashMap<NotificationId, tokio::task::JoinHandle<()>>>,
}

impl DesktopPlatform {
    pub fn new() -> PlatformResult<Self> {
        // Matches the Android/iOS application id `com.varubogu.flequit`.
        let dirs = directories::ProjectDirs::from("com", "varubogu", "flequit").ok_or(
            PlatformError::DirectoryUnavailable {
                kind: "application",
            },
        )?;

        let data = dirs.data_local_dir().to_path_buf();
        let log = data.join("logs");
        let paths = AppPaths::new(
            data,
            dirs.config_dir().to_path_buf(),
            dirs.cache_dir().to_path_buf(),
            log,
        );
        paths.ensure_all_exist()?;

        let os_authentication =
            user_verification::is_set_up().then_some(Capability::OsAuthentication);
        Ok(Self {
            capabilities: Capabilities::from_supported(
                [
                    Capability::SystemTray,
                    Capability::GlobalHotkey,
                    Capability::MultiWindow,
                    Capability::OsTrash,
                    Capability::ArbitraryFilePath,
                    Capability::FolderPicker,
                    Capability::LocalNotification,
                    Capability::FilePicker,
                    Capability::BackgroundSync,
                    Capability::SelfUpdate,
                    Capability::FontEnumeration,
                    Capability::CredentialStore,
                    Capability::BrowserLogin,
                ]
                .into_iter()
                .chain(os_authentication),
            ),
            paths,
            scheduled_notifications: Mutex::new(HashMap::new()),
        })
    }

    fn build_dialog(filter: Option<FileFilter>) -> rfd::AsyncFileDialog {
        let dialog = rfd::AsyncFileDialog::new();
        match filter {
            Some(f) if !f.extensions.is_empty() => {
                let extensions: Vec<&str> = f.extensions.iter().map(String::as_str).collect();
                dialog.add_filter(&f.name, &extensions)
            }
            _ => dialog,
        }
    }

    fn show_notification(request: &NotificationRequest) -> PlatformResult<NotificationId> {
        let payload = request.payload.clone().unwrap_or_default();
        notify_rust::Notification::new()
            .summary(&request.title)
            .body(&request.body)
            .show()
            .map_err(|error| {
                tracing::warn!(%error, "failed to show notification");
                PlatformError::Io {
                    path: None,
                    source: std::io::Error::other(error.to_string()),
                }
            })?;
        Ok(NotificationId(payload))
    }
}

#[async_trait::async_trait]
impl Platform for DesktopPlatform {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn form_factor(&self) -> FormFactor {
        FormFactor::Desktop
    }

    fn paths(&self) -> &AppPaths {
        &self.paths
    }

    fn read_secret(&self, name: &str) -> PlatformResult<Option<Vec<u8>>> {
        match credential_entry(name)?.get_secret() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(credential_error(&error)),
        }
    }

    fn write_secret(&self, name: &str, secret: &[u8]) -> PlatformResult<()> {
        credential_entry(name)?
            .set_secret(secret)
            .map_err(|error| credential_error(&error))
    }

    fn delete_secret(&self, name: &str) -> PlatformResult<()> {
        match credential_entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(credential_error(&error)),
        }
    }

    async fn verify_user(&self, reason: &str) -> PlatformResult<UserVerification> {
        let reason = reason.to_owned();
        // The dialog stays open for as long as the user takes.
        tokio::task::spawn_blocking(move || user_verification::verify(&reason))
            .await
            .map_err(|error| PlatformError::UserVerification(error.to_string()))?
    }

    fn available_fonts(&self) -> PlatformResult<Vec<String>> {
        // The first family of each face is its primary name; the rest are
        // localized aliases for the same family and would only duplicate the
        // list.
        let mut database = fontdb::Database::new();
        database.load_system_fonts();
        let mut families = database
            .faces()
            .filter_map(|face| face.families.first().map(|(name, _)| name.clone()))
            .collect::<Vec<_>>();
        families.sort_unstable();
        families.dedup();
        Ok(families)
    }

    fn system_theme(&self) -> PlatformResult<SystemTheme> {
        dark_light::detect()
            .map(system_theme)
            .map_err(|error| PlatformError::Io {
                path: None,
                source: std::io::Error::other(error.to_string()),
            })
    }

    fn subscribe_system_theme(&self) -> PlatformResult<Box<dyn SystemThemeWatcher>> {
        dark_light::subscribe()
            .map(|watcher| Box::new(DesktopThemeWatcher { watcher }) as Box<dyn SystemThemeWatcher>)
            .map_err(|error| PlatformError::Io {
                path: None,
                source: std::io::Error::other(error.to_string()),
            })
    }

    async fn notification_permission(&self) -> PlatformResult<PermissionState> {
        Ok(PermissionState::Granted)
    }

    async fn request_notification_permission(&self) -> PlatformResult<PermissionState> {
        Ok(PermissionState::Granted)
    }

    async fn notify(&self, request: NotificationRequest) -> PlatformResult<NotificationId> {
        Self::show_notification(&request)
    }

    async fn schedule_notification(
        &self,
        request: NotificationRequest,
        scheduled_at: DateTime<Utc>,
    ) -> PlatformResult<NotificationId> {
        let payload = request.payload.clone().unwrap_or_default();
        let id = NotificationId::scheduled(&payload, &scheduled_at);
        let delay = scheduled_at
            .signed_duration_since(Utc::now())
            .to_std()
            .unwrap_or_default();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Err(error) = Self::show_notification(&request) {
                tracing::warn!(%error, "scheduled notification failed");
            }
        });

        let mut scheduled_notifications = self
            .scheduled_notifications
            .lock()
            .expect("scheduled notifications poisoned");
        scheduled_notifications.retain(|_, handle| !handle.is_finished());
        if let Some(previous) = scheduled_notifications.insert(id.clone(), handle) {
            previous.abort();
        }
        Ok(id)
    }

    async fn cancel_notification(&self, id: &NotificationId) -> PlatformResult<()> {
        if let Some(handle) = self
            .scheduled_notifications
            .lock()
            .expect("scheduled notifications poisoned")
            .remove(id)
        {
            handle.abort();
        }
        Ok(())
    }

    async fn pick_file(&self, filter: Option<FileFilter>) -> PlatformResult<Option<FileHandle>> {
        Ok(Self::build_dialog(filter)
            .pick_file()
            .await
            .map(|f| FileHandle::Path(f.path().to_path_buf())))
    }

    async fn pick_folder(&self) -> PlatformResult<Option<std::path::PathBuf>> {
        Ok(rfd::AsyncFileDialog::new()
            .pick_folder()
            .await
            .map(|folder| folder.path().to_path_buf()))
    }

    async fn save_file(&self, suggested_name: &str) -> PlatformResult<Option<FileHandle>> {
        Ok(rfd::AsyncFileDialog::new()
            .set_file_name(suggested_name)
            .save_file()
            .await
            .map(|f| FileHandle::Path(f.path().to_path_buf())))
    }

    async fn read_file(&self, handle: &FileHandle) -> PlatformResult<Vec<u8>> {
        let path = handle
            .as_path()
            .ok_or(PlatformError::Unsupported("opaque file handles on desktop"))?;
        std::fs::read(path).map_err(|source| PlatformError::Io {
            path: Some(path.to_path_buf()),
            source,
        })
    }

    async fn write_file(&self, handle: &FileHandle, contents: &[u8]) -> PlatformResult<()> {
        let path = handle
            .as_path()
            .ok_or(PlatformError::Unsupported("opaque file handles on desktop"))?;
        std::fs::write(path, contents).map_err(|source| PlatformError::Io {
            path: Some(path.to_path_buf()),
            source,
        })
    }

    fn path_exists(&self, path: &Path) -> PlatformResult<bool> {
        path.try_exists().map_err(|source| PlatformError::Io {
            path: Some(path.to_path_buf()),
            source,
        })
    }

    fn replace_file(&self, path: &Path, contents: &[u8]) -> PlatformResult<()> {
        replace_file(path, contents).map_err(|source| PlatformError::Io {
            path: Some(path.to_path_buf()),
            source,
        })
    }

    fn open_url(&self, url: &str) -> PlatformResult<()> {
        opener::open_browser(url).map_err(|e| PlatformError::Io {
            path: None,
            source: std::io::Error::other(e.to_string()),
        })
    }

    fn open_path(&self, path: &Path) -> PlatformResult<()> {
        opener::open(path).map_err(|e| PlatformError::Io {
            path: Some(path.to_path_buf()),
            source: std::io::Error::other(e.to_string()),
        })
    }

    fn delete_permanently(&self, path: &Path) -> PlatformResult<()> {
        trash::delete(path).map_err(|e| PlatformError::Io {
            path: Some(path.to_path_buf()),
            source: std::io::Error::other(e.to_string()),
        })
    }
}

/// Keeps `Arc<DesktopPlatform>` usable where `Arc<dyn Platform>` is expected.
impl From<DesktopPlatform> for Arc<dyn Platform> {
    fn from(value: DesktopPlatform) -> Self {
        Arc::new(value)
    }
}

/// Service name under which every Flequit secret is filed in the OS store.
const CREDENTIAL_SERVICE: &str = "com.varubogu.flequit";

fn credential_entry(name: &str) -> PlatformResult<keyring::Entry> {
    // `Entry::new` only says that there is no store; the reason is kept here.
    if let Err(error) = keyring::Entry::store_status() {
        return Err(credential_error(error));
    }
    keyring::Entry::new(CREDENTIAL_SERVICE, name).map_err(|error| credential_error(&error))
}

fn credential_error(error: &keyring::Error) -> PlatformError {
    // The message names the store and the failure, never the secret.
    tracing::warn!(%error, "credential store request failed");
    PlatformError::CredentialStore(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::{replace_file, system_theme};
    use crate::SystemTheme;

    #[test]
    fn replacing_a_file_leaves_only_the_new_one() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("work.ics");
        replace_file(&path, b"old").unwrap();
        replace_file(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);

        let missing = folder.path().join("gone").join("work.ics");
        assert!(replace_file(&missing, b"new").is_err());
        assert!(!folder.path().join("gone").exists());
    }

    #[test]
    fn maps_every_detected_theme() {
        assert_eq!(system_theme(dark_light::Mode::Light), SystemTheme::Light);
        assert_eq!(system_theme(dark_light::Mode::Dark), SystemTheme::Dark);
        assert_eq!(
            system_theme(dark_light::Mode::Unspecified),
            SystemTheme::Unspecified
        );
    }
}
