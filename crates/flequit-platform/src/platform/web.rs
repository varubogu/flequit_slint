//! Browser (WebAssembly) backend.
//!
//! A browser stores nothing: the data comes from the sync server and goes back
//! there (`flequit-infrastructure-web`). What this backend provides is a
//! capability set that hides every affordance the browser cannot honour, links
//! that open in a new tab, the clipboard, and a log sink that reaches the developer console.
//!
//! The browser's colour scheme reaches the UI through the window's events, so
//! [`Platform::system_theme`] stays unsupported.
//!
//! [`AppPaths`] points at a virtual root. Nothing in a browser build may touch
//! the filesystem, so the paths exist only to satisfy the trait; any code that
//! actually opens them will fail, which is the intended signal that it has no
//! business running here.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::wasm_bindgen;

use crate::{
    AppPaths, Capabilities, Capability, FileFilter, FileHandle, FormFactor, NotificationId,
    NotificationRequest, PermissionState, Platform, PlatformError, PlatformResult,
};

#[wasm_bindgen]
unsafe extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = log)]
    fn console_log(message: &str);

    #[wasm_bindgen(js_name = open)]
    fn open_window(url: &str, target: &str, features: &str);

    // Missing on a page that did not come over HTTPS, which `catch` covers.
    #[wasm_bindgen(js_namespace = ["navigator", "clipboard"], js_name = writeText, catch)]
    async fn write_to_clipboard(text: &str) -> Result<(), JsValue>;
}

/// Writes one formatted line to the browser's developer console.
pub(super) fn write_to_console(line: &str) {
    console_log(line);
}

pub struct WebPlatform {
    capabilities: Capabilities,
    paths: AppPaths,
}

impl WebPlatform {
    pub fn new() -> PlatformResult<Self> {
        Ok(Self {
            // Advertising a capability the browser cannot honour would put dead
            // buttons in the UI.
            capabilities: Capabilities::from_supported([
                Capability::ServerStorage,
                Capability::CopyButton,
            ]),
            paths: AppPaths::rooted_at(PathBuf::from("/flequit")),
        })
    }
}

#[async_trait::async_trait]
impl Platform for WebPlatform {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn form_factor(&self) -> FormFactor {
        // Only a hint for initial window sizing, and the browser canvas is
        // sized by the page. Layout branches on width regardless.
        FormFactor::Desktop
    }

    fn paths(&self) -> &AppPaths {
        &self.paths
    }

    async fn notification_permission(&self) -> PlatformResult<PermissionState> {
        Ok(PermissionState::Denied)
    }

    async fn request_notification_permission(&self) -> PlatformResult<PermissionState> {
        Ok(PermissionState::Denied)
    }

    async fn notify(&self, _request: NotificationRequest) -> PlatformResult<NotificationId> {
        Err(PlatformError::Unsupported("notifications in the browser"))
    }

    async fn schedule_notification(
        &self,
        _request: NotificationRequest,
        _scheduled_at: DateTime<Utc>,
    ) -> PlatformResult<NotificationId> {
        Err(PlatformError::Unsupported(
            "scheduled notifications in the browser",
        ))
    }

    async fn cancel_notification(&self, _id: &NotificationId) -> PlatformResult<()> {
        Err(PlatformError::Unsupported(
            "scheduled notifications in the browser",
        ))
    }

    async fn pick_file(&self, _filter: Option<FileFilter>) -> PlatformResult<Option<FileHandle>> {
        Err(PlatformError::Unsupported("the file picker in the browser"))
    }

    async fn save_file(&self, _suggested_name: &str) -> PlatformResult<Option<FileHandle>> {
        Err(PlatformError::Unsupported("the save dialog in the browser"))
    }

    async fn read_file(&self, _handle: &FileHandle) -> PlatformResult<Vec<u8>> {
        Err(PlatformError::Unsupported("file access in the browser"))
    }

    async fn write_file(&self, _handle: &FileHandle, _contents: &[u8]) -> PlatformResult<()> {
        Err(PlatformError::Unsupported("file access in the browser"))
    }

    async fn copy_text(&self, text: &str) -> PlatformResult<()> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let text = text.to_string();
        // What JavaScript hands out is not `Send`, so only the outcome comes back.
        wasm_bindgen_futures::spawn_local(async move {
            let _ = sender.send(write_to_clipboard(&text).await.is_ok());
        });
        match receiver.await {
            Ok(true) => Ok(()),
            _ => Err(PlatformError::PermissionDenied("clipboard")),
        }
    }

    fn open_url(&self, url: &str) -> PlatformResult<()> {
        // Follows a click, so popup blockers let it through. The page behind the
        // link gets no way back to this one, which also hides whether it opened.
        open_window(url, "_blank", "noopener,noreferrer");
        Ok(())
    }

    fn open_path(&self, path: &Path) -> PlatformResult<()> {
        let _ = path;
        Err(PlatformError::Unsupported("opening paths in the browser"))
    }

    fn delete_permanently(&self, path: &Path) -> PlatformResult<()> {
        let _ = path;
        Err(PlatformError::Unsupported("deleting files in the browser"))
    }
}
