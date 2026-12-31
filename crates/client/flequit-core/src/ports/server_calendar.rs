//! 同期サーバによる予定表の配信の口
//!
//! 設計: `docs/ja/develop/design/data/calendar-delivery.md`

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::server_sync::{ServerConnection, ServerSyncError};
use super::signing::SecretStore;

/// 1 人が作れる配信の数
pub const MAX_SERVER_CALENDARS: usize = 20;

/// 配信の中身
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerCalendarSettings {
    pub name: String,
    /// 内部クエリ
    pub query: String,
    /// IANA の名前
    pub timezone: String,
}

/// 配信が止まっているか、欠けている理由
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerCalendarProblem {
    /// 条件が、今はもう無いものを指している
    Condition,
    /// サーバが文書をまだ組み立て終えていない
    NotReady,
    /// 読めるプロジェクトがサーバに 1 つも無い
    NoProjects,
    /// サーバが中身を読めない方式
    Sealed,
    /// 配っているが、サーバが読めないプロジェクトの分が欠けている
    Incomplete,
    /// この版のアプリが知らない理由
    Unknown,
}

/// サーバにある配信
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerCalendar {
    pub id: String,
    pub settings: ServerCalendarSettings,
    pub last_fetched_at: Option<DateTime<Utc>>,
    pub problem: Option<ServerCalendarProblem>,
}

#[async_trait]
pub trait ServerCalendarPort: Send + Sync {
    async fn server_calendars<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Vec<ServerCalendar>, ServerSyncError>;

    /// 配信を作り、その URL を返す。URL は後から見られない
    async fn create_server_calendar<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        settings: &ServerCalendarSettings,
        store: &S,
    ) -> Result<String, ServerSyncError>;

    async fn change_server_calendar<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        settings: &ServerCalendarSettings,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    /// URL を作り直して返す。前の URL は使えなくなる
    async fn rotate_server_calendar<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        store: &S,
    ) -> Result<String, ServerSyncError>;

    async fn delete_server_calendar<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        store: &S,
    ) -> Result<(), ServerSyncError>;
}
