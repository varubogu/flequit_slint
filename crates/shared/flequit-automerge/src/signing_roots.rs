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
use serde::{Deserialize, Serialize};

use crate::ContentError;
use crate::collection::{Collection, read_collection};

/// ドキュメント直下のキー
pub const SIGNING_ROOTS_KEY: &str = "signing_roots";

/// ②の起点
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningRoot {
    pub user_id: UserId,
    /// 起点（鍵 ID、16 進）
    pub root: String,
    pub updated_at: DateTime<Utc>,
    pub updated_by: UserId,
}

pub const SIGNING_ROOTS: Collection<SigningRoot> =
    Collection::new(SIGNING_ROOTS_KEY, |entry| entry.user_id.to_string());

/// メモリの中の文書にある起点
pub fn signing_roots_in(doc: &Automerge) -> Result<Vec<SigningRoot>, ContentError> {
    signing_roots_of(doc)
}

pub fn signing_roots_of(doc: &impl ReadDoc) -> Result<Vec<SigningRoot>, ContentError> {
    read_collection(doc, &SIGNING_ROOTS)
}
