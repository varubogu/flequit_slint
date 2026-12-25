use flequit_infrastructure_automerge::signatures::SignatureError;
use thiserror::Error;

/// 届いた荷やアクセスの一覧が正しくない
#[derive(Debug, Error)]
pub enum SyncError {
    #[error("malformed sync data: {0}")]
    Malformed(String),
    /// 本体の変更が、記録の指す変更と違う
    #[error("the changes do not match their signature record")]
    ChangesMismatch,
    #[error(transparent)]
    Signature(#[from] SignatureError),
}
