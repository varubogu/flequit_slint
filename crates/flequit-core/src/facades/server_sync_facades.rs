//! 同期サーバ（`docs/ja/develop/design/data/server-sync.md`）

pub use crate::ports::server_sync::{
    ServerLogin, ServerNotices, ServerSyncError, ServerSyncReport,
};
pub use crate::services::server_sync_service::{
    LoginOutcome, ServerPendingDevice, ServerProject, ServerStatus, account_page, approve_device,
    approve_with_recovery, begin_login, finish_login, let_server_read, notices, pending_devices,
    prepare_recovery, projects, reject_device, retry_delay, set_project_on_server, sign_out,
    status, sync_now, unsent_projects,
};
