use thiserror::Error;

/// 文書の読み書きで起きる失敗
#[derive(Debug, Error)]
pub enum ContentError {
    #[error("Automerge error: {0}")]
    Automerge(String),
    #[error("Serialization error: {0}")]
    Serialization(String),
    #[error("Not found: {0}")]
    NotFound(String),
    #[error("Invalid operation: {0}")]
    InvalidOperation(String),
}

impl From<automerge::AutomergeError> for ContentError {
    fn from(err: automerge::AutomergeError) -> Self {
        Self::Automerge(err.to_string())
    }
}

impl From<serde_json::Error> for ContentError {
    fn from(err: serde_json::Error) -> Self {
        Self::Serialization(err.to_string())
    }
}
