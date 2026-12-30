use std::time::Duration;

use flequit_infrastructure_automerge::signatures::SignatureError;
use flequit_sync::SyncError;
use sea_orm::DbErr;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    /// 無いか、読む権限が無い。どちらかは区別して伝えない
    #[error("not found")]
    NotFound,
    /// 読めるが、その操作はできない
    #[error("not allowed: {0}")]
    NotAllowed(&'static str),
    /// 届いたものが正しくない
    #[error("invalid request: {0}")]
    Invalid(String),
    /// アクセスの一覧が、今のものの続きになっていない
    #[error("the access list does not follow the current one")]
    StaleAccess,
    /// 置き場の鍵の世代が変わっている。新しい鍵を受け取ってやり直す
    #[error("the key of the space has changed")]
    OldKey,
    /// 端末の求める方式で、このサーバは預からない
    #[error("this server keeps content in another mode")]
    OtherMode,
    /// 切り替えられない置き場が残っている
    #[error("{0}")]
    NotReady(String),
    /// ログインの情報、トークン、1 度きりの値のどれかが正しくないか、期限が切れている
    #[error("the credentials are not valid")]
    BadCredentials,
    /// 交換済みのリフレッシュトークンがもう一度使われた。セッションは失効させた
    #[error("the refresh token was used twice")]
    TokenReused,
    /// 端末が承認されていない
    #[error("the device is not approved")]
    DeviceNotApproved,
    /// 変更を書ける役割でない
    #[error("the person may not write here")]
    NotAWriter,
    /// 置き場の持ち主が、保存量の上限に達している
    #[error("the owner of the space has used up the storage")]
    OverLimit,
    /// Web のための鍵を、利用者がまだ認めていないか、認めるのをやめた
    #[error("the server has no approved key of the user")]
    NotDelegated,
    /// メールアドレス、②、アカウントのどれかが、すでに別のものと結び付いている
    #[error("already in use: {0}")]
    AlreadyInUse(&'static str),
    /// ログインの失敗が続いたので、しばらく受け付けない
    #[error("too many attempts")]
    TooManyAttempts(Duration),
    /// 設定が合わない（保存時の鍵、データベースの種類）
    #[error("{0}")]
    Configuration(String),
    /// 保存してあるものが読めない
    #[error("stored data is corrupt: {0}")]
    Corrupt(String),
    #[error(transparent)]
    Database(#[from] DbErr),
}

impl From<SyncError> for StoreError {
    fn from(error: SyncError) -> Self {
        Self::Invalid(error.to_string())
    }
}

impl From<SignatureError> for StoreError {
    fn from(error: SignatureError) -> Self {
        Self::Invalid(error.to_string())
    }
}
