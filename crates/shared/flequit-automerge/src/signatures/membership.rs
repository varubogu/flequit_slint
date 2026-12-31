use automerge::{Automerge, ObjType, ROOT, ReadDoc, Value};
use flequit_model::types::id_types::UserId;
use serde_json::Value as Json;

use super::record::ChangeHash;
use crate::json::read::read_map_at;

/// ある時点のプロジェクトの所有者とメンバー
#[derive(PartialEq, Debug)]
pub struct Membership {
    owner: Option<String>,
    members: Json,
}

impl Membership {
    pub fn at(document: &Automerge, heads: &[ChangeHash]) -> Self {
        let heads: Vec<automerge::ChangeHash> = heads
            .iter()
            .map(|hash| automerge::ChangeHash(*hash))
            .collect();
        let get = |key: &str| document.get_at(ROOT, key, &heads).ok().flatten();
        Self {
            owner: get("owner_id").and_then(|(value, _)| value.to_str().map(str::to_string)),
            members: match get("members") {
                Some((Value::Object(ObjType::Map), members)) => {
                    read_map_at(document, &members, &heads)
                }
                _ => Json::Null,
            },
        }
    }

    pub fn is_owned_by(&self, user: &UserId) -> bool {
        self.owner.as_deref() == Some(user.to_string().as_str())
    }

    /// だれかと共有したことがあるか
    pub fn has_members(&self) -> bool {
        !self.members.is_null()
    }
}
