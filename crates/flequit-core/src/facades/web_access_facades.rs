//! ブラウザの画面を使うこと（`docs/ja/develop/design/data/web-app.md`）

pub use crate::ports::web_access::{ServerSession, WaitingBrowser};
pub use crate::services::web_access_service::{
    WebAccess, access, approve_browser, end, leave, sessions, turn_off, turn_on, waiting_browsers,
};
