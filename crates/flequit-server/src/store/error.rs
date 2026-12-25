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
