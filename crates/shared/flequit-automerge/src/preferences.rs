//! ②の個人設定の文書の形

use automerge::{Automerge, ROOT, ReadDoc};
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use serde_json::Value as Json;

use crate::ContentError;
use crate::json::read::read_value;

/// ドキュメント直下のキー。中は `{project_id}/{tag_id}`
pub const TAG_BOOKMARKS: &str = "tag_bookmarks";

/// メモリの中の個人設定の文書にあるブックマーク
pub fn tag_bookmarks_in(doc: &Automerge) -> Result<Vec<TagBookmark>, ContentError> {
    let Some((value, projects)) = doc.get(ROOT, TAG_BOOKMARKS)? else {
        return Ok(Vec::new());
    };
    let Json::Object(projects) = read_value(doc, &value, &projects) else {
        return Ok(Vec::new());
    };
    projects
        .into_iter()
        .filter_map(|(_, tags)| match tags {
            Json::Object(tags) => Some(tags),
            _ => None,
        })
        .flatten()
        // 以前の削除が残した null は読み飛ばす
        .filter(|(_, bookmark)| !bookmark.is_null())
        .map(|(_, bookmark)| Ok(serde_json::from_value(bookmark)?))
        .collect()
}
