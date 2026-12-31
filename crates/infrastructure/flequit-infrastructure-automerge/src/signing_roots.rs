//! 起点の一覧（[`SigningRoot`]）を、開いている文書で読み書きする

use flequit_automerge::signing_roots::{SIGNING_ROOTS, SigningRoot};
use flequit_repository::RepositoryError;

use super::document::Document;

/// 文書にある起点
pub async fn read_signing_roots(document: &Document) -> Result<Vec<SigningRoot>, RepositoryError> {
    Ok(document.load_collection(&SIGNING_ROOTS).await?)
}

/// 起点を 1 つの変更で書く（署名は呼び出し側が反映の前後で行う）
pub async fn write_signing_roots(
    document: &Document,
    entries: &[SigningRoot],
) -> Result<(), RepositoryError> {
    Ok(document.put_entries(&SIGNING_ROOTS, entries).await?)
}
