use thiserror::Error;

/// サーバとのやり取りの失敗
#[derive(Clone, PartialEq, Eq, Debug, Error)]
pub enum RemoteError {
    #[error("the server address is not usable: {0}")]
    BadAddress(String),
    /// つながらない、途中で切れた、サーバの中の失敗。後でやり直せる
    #[error("cannot reach the server: {0}")]
    Unreachable(String),
    /// トークンが無効。ログインし直す
    #[error("the login is no longer valid")]
    LoginRequired,
    /// 端末がまだ承認されていない
    #[error("this device is not approved")]
    NotApproved,
    /// サーバが断った。同じ要求をやり直しても変わらない
    #[error("the server refused the request ({code}): {message}")]
    Refused { code: String, message: String },
    /// Flequit のサーバではないか、版が合わない
    #[error("the server answered with something else than expected: {0}")]
    Unexpected(String),
}
