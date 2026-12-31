//! サーバとのやりとりの口

use flequit_core::ports::server_sync::ServerSyncError;
use flequit_model::types::id_types::ProjectId;
use flequit_web_api::{
    ApproveBrowser, AskToJoin, Document, DocumentId, Documents, JoinRequest, JoinRequests,
};
use flequit_web_api::{Logins, WaitingBrowsers, WebAccess, WriteRequest, Written};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransportError {
    /// つながらないか、サーバが今は答えられない。同じ要求をやり直せる
    #[error("cannot reach the server: {0}")]
    Unavailable(String),
    #[error("the login is no longer valid")]
    LoginRequired,
    /// このブラウザがまだ承認されていない
    #[error("this browser is not approved")]
    NotApproved,
    #[error("the server does not have it")]
    NotFound,
    /// 置き場の持ち主が、保存量の上限に達している
    #[error("the owner has used up the storage on the server")]
    Full,
    /// サーバが断った。やり直しても変わらない
    #[error("the server refused: {0}")]
    Refused(String),
}

impl TransportError {
    /// 要求そのものが断られたか。違えば、状況が変わった後に同じ要求が通りうる
    pub(crate) fn is_final(&self) -> bool {
        matches!(self, Self::NotFound | Self::Full | Self::Refused(_))
    }
}

impl From<TransportError> for ServerSyncError {
    fn from(error: TransportError) -> Self {
        let message = error.to_string();
        match error {
            TransportError::Unavailable(why) => Self::Unreachable(why),
            TransportError::LoginRequired => Self::LoginRequired,
            TransportError::NotApproved => Self::NotApproved,
            TransportError::NotFound => Self::NotThere(message),
            TransportError::Full => Self::Full,
            TransportError::Refused(why) => Self::Refused(why),
        }
    }
}

/// サーバへの要求（`docs/ja/develop/design/api/api.md` の `/v1/web/…`）。返す future は `Send` でなくてよい
pub trait Transport {
    type Notices: TransportNotices;

    fn documents(&self) -> impl Future<Output = Result<Documents, TransportError>>;
    fn document(&self, id: DocumentId) -> impl Future<Output = Result<Document, TransportError>>;
    /// 応答が届かなければ、同じ要求で呼び直してよい
    fn write(
        &self,
        request: &WriteRequest,
    ) -> impl Future<Output = Result<Written, TransportError>>;
    fn join_requests(&self) -> impl Future<Output = Result<JoinRequests, TransportError>>;
    fn decline(&self, request: &JoinRequest) -> impl Future<Output = Result<(), TransportError>>;
    fn ask_to_join(&self, request: &AskToJoin) -> impl Future<Output = Result<(), TransportError>>;
    /// 参加の依頼を取り下げる
    fn withdraw(&self, id: ProjectId) -> impl Future<Output = Result<(), TransportError>>;
    /// 退出する
    fn leave(&self, id: ProjectId) -> impl Future<Output = Result<(), TransportError>>;
    /// 承認された後の後始末をしてもらう（[`Documents::is_unsettled`]）
    fn settle(&self) -> impl Future<Output = Result<(), TransportError>>;
    fn web_access(&self) -> impl Future<Output = Result<WebAccess, TransportError>>;
    fn waiting_browsers(&self) -> impl Future<Output = Result<WaitingBrowsers, TransportError>>;
    fn approve_browser(
        &self,
        id: Uuid,
        request: &ApproveBrowser,
    ) -> impl Future<Output = Result<(), TransportError>>;
    fn logins(&self) -> impl Future<Output = Result<Logins, TransportError>>;
    fn end_login(&self, id: Uuid) -> impl Future<Output = Result<(), TransportError>>;
    /// このブラウザをサインアウトする。できれば、ページごと閉じるので戻らない
    fn sign_out(&self) -> impl Future<Output = Result<(), TransportError>>;
    /// 更新の合図を受け取り始める。合図が実際に届くと分かってから返る
    fn notices(&self) -> impl Future<Output = Result<Self::Notices, TransportError>>;
}

pub trait TransportNotices {
    /// 次の合図を待つ。つながりが終わったら `false`
    fn changed(&mut self) -> impl Future<Output = bool>;
}
