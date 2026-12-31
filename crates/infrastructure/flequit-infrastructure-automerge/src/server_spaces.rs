//! 参加を頼んだ置き場の一覧（[`ServerSpace`]）を、開いている文書で読み書きする

use flequit_automerge::server_spaces::{SERVER_SPACES, ServerSpace};
use flequit_repository::RepositoryError;

use super::document::Document;

pub async fn read_server_spaces(document: &Document) -> Result<Vec<ServerSpace>, RepositoryError> {
    Ok(document.load_collection(&SERVER_SPACES).await?)
}

/// 1 つの変更で書く（署名は呼び出し側が反映の前後で行う）
pub async fn write_server_spaces(
    document: &Document,
    entries: &[ServerSpace],
) -> Result<(), RepositoryError> {
    Ok(document.put_entries(&SERVER_SPACES, entries).await?)
}
