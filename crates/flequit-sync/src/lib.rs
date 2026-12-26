//! 端末と同期サーバの共通部分
//!
//! - [`Item`]（荷）: 送受信と保存の単位。署名の記録 1 件と、その変更
//! - [`api`]: API の要求と応答の型
//! - [`LinkProof`][]: サーバのアカウントに②を結び付けるときの、鍵を持つことの証明
//! - [`KeyRing`][]: サーバに読ませない方式（`sealed`）の、置き場の鍵と封
//! - [`AccessList`]（アクセスの一覧）: 置き場を読み書きできる人を、所有者が署名したもの
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`

mod access;
pub mod api;
mod change;
mod error;
mod item;
mod link;
mod seal;

pub use access::{AccessList, AccessListDraft, AccessMember, KeyEpoch, Principal};
pub use change::ChangeReport;
pub use error::SyncError;
pub use item::{DocumentBuilder, DocumentDigest, Item, ItemBody, decode_changes, encode_changes};
pub use link::LinkProof;
pub use seal::{KeyRing, KeyWrap, PreviousKey, ReceiveSecret};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// 置き場の ID。サーバが採番する
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct SpaceId(pub Uuid);

/// サーバが中身を読めるか（`server-content-modes.md`）
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentMode {
    /// サーバが中身を読める
    Readable,
    /// 端末が封をしていて、サーバは読めない
    Sealed,
}

impl ContentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Readable => "readable",
            Self::Sealed => "sealed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "readable" => Some(Self::Readable),
            "sealed" => Some(Self::Sealed),
            _ => None,
        }
    }
}

/// 置き場に入る文書の種類
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    Project,
    Profile,
    Preferences,
}

impl DocumentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Profile => "profile",
            Self::Preferences => "preferences",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "project" => Some(Self::Project),
            "profile" => Some(Self::Profile),
            "preferences" => Some(Self::Preferences),
            _ => None,
        }
    }
}
