//! 外部カレンダーへの書き出し 1 件の設定モデル

use serde::{Deserialize, Serialize};

/// 検索に当たるタスクを `.ics` に書き出す設定 1 件。端末ごと
/// （`docs/ja/develop/design/data/calendar-export.md`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarFeed {
    pub id: String,
    /// カレンダーの名前
    pub name: String,
    /// 書き出すタスクを選ぶ内部クエリ（`searchQuery` と同じ形式）。空ならすべてのタスク
    #[serde(default)]
    pub query: String,
    /// 書き出し先のファイル（絶対パス）
    pub file: String,
}
