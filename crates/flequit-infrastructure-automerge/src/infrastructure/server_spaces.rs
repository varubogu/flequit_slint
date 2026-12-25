//! 招待コードで参加を頼んだ、同期サーバの置き場の一覧
//!
//! 個人設定の文書に置き、自分の他の端末へ伝える。サーバや他の人が勝手に見せてきた置き場を、
//! 頼んだものと区別するのに使う。
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`「プロジェクトの共有」

use chrono::{DateTime, Utc};
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::collection::Collection;
use super::document::Document;

/// 参加がどこまで進んだか
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinStage {
    /// 頼んで、所有者の承認を待っている
    Waiting,
    /// 1 度は読めるようになった
    Joined,
    /// 取り下げたか、退出したか、外された
    Left,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSpace {
    pub space_id: Uuid,
    pub project_id: ProjectId,
    /// 招待コードにあった所有者と、その起点（鍵 ID、16 進）
    pub owner_id: UserId,
    pub owner_root: String,
    pub stage: JoinStage,
    pub updated_at: DateTime<Utc>,
    pub updated_by: UserId,
}

const SERVER_SPACES: Collection<ServerSpace> =
    Collection::new("server_spaces", |entry| entry.space_id.to_string());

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
