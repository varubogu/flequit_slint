//! 他の②の起点（鍵の一覧を評価し始める鍵 ID）を、署名付きで伝える一覧
//!
//! 同じ形で 2 つの文書に置く。どちらも、書いた②を信用する人だけがその起点を信用する。
//!
//! - プロジェクト: 所有者がメンバーの起点を書く。メンバーどうしが互いの変更を確かめられる
//! - 個人設定: その②の端末が、共有プロジェクトで知った起点を書く。自分の他の端末へ伝わる
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`「メンバーの起点」

use automerge::{Automerge, ReadDoc};
use chrono::{DateTime, Utc};
use flequit_model::types::id_types::UserId;
use flequit_types::errors::repository_error::RepositoryError;
use serde::{Deserialize, Serialize};

use super::collection::{Collection, read_collection};
use super::document::Document;
use crate::errors::automerge_error::AutomergeError;

/// ドキュメント直下のキー
pub(crate) const SIGNING_ROOTS_KEY: &str = "signing_roots";

/// ②の起点
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningRoot {
    pub user_id: UserId,
    /// 起点（鍵 ID、16 進）
    pub root: String,
    pub updated_at: DateTime<Utc>,
    pub updated_by: UserId,
}

pub(crate) const SIGNING_ROOTS: Collection<SigningRoot> =
    Collection::new(SIGNING_ROOTS_KEY, |entry| entry.user_id.to_string());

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

/// メモリの中の文書にある起点
pub fn signing_roots_in(doc: &Automerge) -> Result<Vec<SigningRoot>, AutomergeError> {
    signing_roots_of(doc)
}

pub(crate) fn signing_roots_of(doc: &impl ReadDoc) -> Result<Vec<SigningRoot>, AutomergeError> {
    read_collection(doc, &SIGNING_ROOTS)
}
