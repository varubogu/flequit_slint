//! API の要求と応答の型。サーバと端末の両方が使う
//!
//! 一覧と意味は `docs/ja/develop/design/api/api.md`。成功の応答はどれも [`Success`]、
//! 失敗は [`Failure`] に包む。

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::SignatureRecord;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{ContentMode, DocumentKind, Item, ItemBody, SpaceId, SyncError};

/// 同期の形式の版。サーバと端末で違えば同期しない
pub const SYNC_FORMAT: u32 = 1;

#[derive(Serialize, Deserialize, Debug)]
pub struct Success<T> {
    pub status: String,
    pub data: T,
}

impl<T> Success<T> {
    pub fn new(data: T) -> Self {
        Self {
            status: "success".into(),
            data,
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Failure {
    pub status: String,
    pub error: FailureDetail,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct FailureDetail {
    pub code: String,
    pub message: String,
}

impl Failure {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status: "error".into(),
            error: FailureDetail {
                code: code.into(),
                message: message.into(),
            },
        }
    }
}

/// 中身の無い成功
#[derive(Serialize, Deserialize, Debug)]
pub struct Done {}

#[derive(Serialize, Deserialize, Debug)]
pub struct ServerInfo {
    pub sync_format: u32,
    pub content: ContentMode,
    pub registration: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "grant_type", rename_all = "snake_case")]
pub enum TokenRequest {
    AuthorizationCode { code: String, code_verifier: String },
    RefreshToken { refresh_token: String },
}

#[derive(Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    /// 秒
    pub expires_in: u64,
    pub user_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct RevokeRequest {
    pub refresh_token: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Challenge {
    /// 16 進
    pub nonce: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct LinkRequest {
    pub user_id: String,
    /// 指紋の起点（復旧鍵の鍵 ID）、16 進
    pub root: String,
    /// 端末鍵の公開鍵、16 進
    pub public_key: String,
    pub nonce: String,
    /// [`crate::LinkProof`] の署名、base64url
    pub sig: String,
    /// 端末が知っている鍵の一覧の項目
    #[serde(default)]
    pub keys: Vec<Value>,
}

/// 端末から見た、自分の結び付きの様子
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Me {
    pub user_id: Option<String>,
    pub root: Option<String>,
    /// この端末が承認済みか
    pub is_approved: bool,
    /// ログインに使うメールアドレス
    pub email: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Keys {
    pub keys: Vec<Value>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Added {
    pub added: usize,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct DeviceRequests {
    pub requests: Vec<DeviceRequest>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct DeviceRequest {
    pub id: Uuid,
    pub public_key: String,
    pub device_name: String,
    pub created_at: i64,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct CreateSpace {
    /// 署名の文書 ID、16 進
    pub doc: String,
    pub kind: DocumentKind,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct CreatedSpace {
    pub space_id: SpaceId,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct SyncStatus {
    /// データベースの識別子。前と違えば、受け取った位置を忘れて初めから受け取る
    pub store_id: Uuid,
    pub spaces: Vec<SpaceSummary>,
}

/// 読める置き場 1 つの様子
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct SpaceSummary {
    pub space_id: SpaceId,
    pub doc: String,
    pub kind: DocumentKind,
    pub mode: ContentMode,
    /// 要求した人の役割（`owner` 等）
    pub role: String,
    /// 最後の荷の通し番号。荷が無ければ 0
    pub last_seq: u64,
    /// 最後のアクセスの一覧の連番
    pub access_seq: u64,
    /// 鍵 ID（16 進）ごとの、最後の記録の連番
    pub record_seqs: BTreeMap<String, u64>,
    /// 参加の依頼の数。所有者にだけ知らせる
    pub member_requests: u64,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct AskToJoin {
    /// 所有者に見せる名前
    pub display_name: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct MemberRequests {
    /// 古い順
    pub requests: Vec<MemberRequest>,
}

/// 共有しているプロジェクトへの参加を頼んでいる人
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct MemberRequest {
    pub user_id: String,
    /// 指紋の起点（復旧鍵の鍵 ID）、16 進
    pub root: String,
    pub display_name: String,
    pub created_at: i64,
}

/// 送受信する荷
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WireItem {
    /// 署名の記録（`{鍵 ID}.jsonl` の 1 行）
    pub record: Value,
    pub mode: ContentMode,
    /// `mode` が `sealed` のときの、封じた鍵の世代
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u32>,
    /// 本体、base64url
    pub body: String,
}

impl WireItem {
    pub fn new(item: &Item) -> Self {
        Self {
            record: serde_json::from_str(&item.record.to_json_line())
                .expect("a record always serializes to JSON"),
            mode: item.body.mode(),
            epoch: match item.body {
                ItemBody::Readable(_) => None,
                ItemBody::Sealed { epoch, .. } => Some(epoch),
            },
            body: URL_SAFE_NO_PAD.encode(item.body.bytes()),
        }
    }

    pub fn parse(&self) -> Result<Item, SyncError> {
        let bytes = URL_SAFE_NO_PAD
            .decode(&self.body)
            .map_err(|e| SyncError::Malformed(format!("item body: {e}")))?;
        Ok(Item {
            record: SignatureRecord::from_json_line(&self.record.to_string())?,
            body: match (self.mode, self.epoch) {
                (ContentMode::Readable, None) => ItemBody::Readable(bytes),
                (ContentMode::Sealed, Some(epoch)) => ItemBody::Sealed { epoch, bytes },
                _ => {
                    return Err(SyncError::Malformed(
                        "a key epoch belongs to a sealed item, and only to it".into(),
                    ));
                }
            },
        })
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub struct PushItems {
    pub items: Vec<WireItem>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct PushResults {
    /// 送った順
    pub results: Vec<PushResult>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum PushResult {
    /// 預かった（か、前に預かっていた）。通し番号
    Stored(u64),
    /// 拒んだ理由
    Rejected(String),
}

#[derive(Serialize, Deserialize, Debug)]
pub struct ReceivedItems {
    pub items: Vec<ReceivedItem>,
    /// この後にまだ荷がある
    pub has_more: bool,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct ReceivedItem {
    pub seq: u64,
    #[serde(flatten)]
    pub item: WireItem,
}

/// アクセスの一覧（[`crate::AccessList`] の JSON）。古い順
#[derive(Serialize, Deserialize, Debug)]
pub struct AccessLists {
    pub lists: Vec<Value>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct PutAccess {
    pub list: Value,
}

#[cfg(test)]
mod tests {
    use flequit_infrastructure_automerge::signatures::{RecordKind, SecretKey, SignedDocumentId};

    use super::*;

    #[test]
    fn items_survive_the_wire() {
        let record = SignatureRecord::sign(
            &SecretKey::generate(),
            RecordKind::Changes,
            SignedDocumentId([1; 16]),
            None,
            vec![[2; 32]],
        );
        for body in [
            ItemBody::Readable(vec![0, 1, 255]),
            ItemBody::Sealed {
                epoch: 3,
                bytes: vec![9],
            },
        ] {
            let item = Item {
                record: record.clone(),
                body,
            };
            let received = ReceivedItem {
                seq: 7,
                item: WireItem::new(&item),
            };
            let json = serde_json::to_string(&received).unwrap();
            let back: ReceivedItem = serde_json::from_str(&json).unwrap();
            assert_eq!(back.seq, 7);
            assert_eq!(back.item.parse().unwrap(), item);
        }
    }

    #[test]
    fn a_readable_item_has_no_key_epoch() {
        let item = Item {
            record: SignatureRecord::sign(
                &SecretKey::generate(),
                RecordKind::Changes,
                SignedDocumentId([1; 16]),
                None,
                vec![[2; 32]],
            ),
            body: ItemBody::Readable(Vec::new()),
        };
        let mut wire = WireItem::new(&item);
        wire.epoch = Some(1);
        assert!(wire.parse().is_err());
    }
}
