//! ブラウザの画面を使うための口: サーバに委ねる鍵、待っているブラウザの承認、ログイン中の端末
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「ログインと承認」「サーバに委ねる鍵」

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::ports::server_sync::{ServerConnection, ServerSyncError};
use crate::ports::signing::SecretStore;

/// ブラウザでの変更に、サーバが代わりに署名する鍵
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebKey {
    /// 公開鍵（16 進）
    pub public_key: String,
    /// 鍵の一覧で認めてある
    pub is_approved: bool,
    /// 認めてあるが、端末鍵が無い（アプリを使っていない）
    pub is_web_only: bool,
}

/// ログインして、承認を待っているブラウザ
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingBrowser {
    pub id: String,
    /// 名乗っているだけの名前
    pub name: String,
    /// そのブラウザの画面にも出ている
    pub confirmation_code: String,
}

/// アカウントにログイン中の端末かブラウザ
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSession {
    pub id: String,
    pub name: String,
    pub is_browser: bool,
    pub last_used_at: Option<DateTime<Utc>>,
    /// この端末（ブラウザ）自身
    pub is_current: bool,
}

/// ブラウザの画面が無いサーバと、中身を読めない方式のサーバは
/// [`ServerSyncError::NotThere`]・[`ServerSyncError::ContentChanged`] を返す
#[async_trait]
pub trait WebAccessPort: Send + Sync {
    /// まだ作っていなければ `None`
    async fn web_key<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Option<WebKey>, ServerSyncError>;

    /// 無ければサーバに作らせる。認めるまでは何もできない鍵
    async fn make_web_key<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<WebKey, ServerSyncError>;

    async fn waiting_browsers<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Vec<WaitingBrowser>, ServerSyncError>;

    /// `confirmation_code` は利用者が見比べた値。違えばサーバが断る
    async fn approve_browser<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        confirmation_code: &str,
        store: &S,
    ) -> Result<(), ServerSyncError>;

    async fn server_sessions<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Vec<ServerSession>, ServerSyncError>;

    async fn end_server_session<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        store: &S,
    ) -> Result<(), ServerSyncError>;
}
