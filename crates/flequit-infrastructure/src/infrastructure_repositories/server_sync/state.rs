//! サーバとのやり取りで端末が覚えること（`{automerge}/servers/`）
//!
//! 無くしても、次の同期で初めから受け取り直すだけで済む。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use flequit_core::ports::server_sync::PendingJoin;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::signatures::ChangeHash;
use flequit_model::types::id_types::DeviceId;
use flequit_sync::{AccessList, ContentMode};
use flequit_types::errors::repository_error::RepositoryError;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::folder_sync::write_atomic;

fn io(error: std::io::Error) -> RepositoryError {
    RepositoryError::IOError(error.to_string())
}

fn servers_dir(automerge_dir: &Path) -> PathBuf {
    automerge_dir.join("servers")
}

fn state_file(automerge_dir: &Path, device_id: &DeviceId) -> PathBuf {
    servers_dir(automerge_dir).join(format!("{device_id}.json"))
}

fn pending_file(automerge_dir: &Path) -> PathBuf {
    servers_dir(automerge_dir).join("pending-join")
}

/// 受け取った荷の記録と文書を、取り込む間だけ並べる場所
pub(super) fn incoming_dir(automerge_dir: &Path, device_id: &DeviceId) -> PathBuf {
    servers_dir(automerge_dir).join(format!("{device_id}.incoming"))
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, RepositoryError> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| RepositoryError::ConversionError(format!("{}: {e}", path.display()))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io(error)),
    }
}

fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), RepositoryError> {
    let bytes =
        serde_json::to_vec(value).map_err(|e| RepositoryError::ConversionError(e.to_string()))?;
    write_atomic(path, &bytes)
}

fn remove(path: &Path) -> Result<(), RepositoryError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(io(error)),
        _ => Ok(()),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct ServerState {
    /// サーバのデータベースの識別子
    pub store_id: Option<Uuid>,
    /// 置き場を作る方式。ログインしたときに見せたもの。サーバが後で `readable` と言っても、利用者が
    /// 同意するまでは変えない
    #[serde(default)]
    pub content: Option<ContentMode>,
    /// 最後に見た、運営者が変えようとしている先の方式
    #[serde(default)]
    pub target: Option<ContentMode>,
    /// 運営者に中身を見せてよいと、利用者が決めた
    #[serde(default)]
    pub accepts_readable: bool,
    pub spaces: BTreeMap<Uuid, SpaceState>,
}

/// 置き場 1 つについて覚えること
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SpaceState {
    /// 文書のファイル名。署名の文書 ID からは戻せないので覚えておく
    pub document: String,
    /// 受け取った最後の通し番号
    pub received: u64,
    /// 最後の同期の時点の、手元の文書の先頭（16 進）
    pub heads: Vec<String>,
    /// `heads` までをすべて送ってある
    pub is_sent: bool,
    /// 最後に見たアクセスの一覧（JSON）
    #[serde(default)]
    pub access: Option<String>,
}

impl SpaceState {
    pub(super) fn new(doc_type: &DocumentType) -> Self {
        Self {
            document: doc_type.filename(),
            received: 0,
            heads: Vec::new(),
            is_sent: false,
            access: None,
        }
    }

    pub(super) fn doc_type(&self) -> Option<DocumentType> {
        DocumentType::from_filename(&self.document)
    }

    pub(super) fn access(&self) -> Option<AccessList> {
        AccessList::from_json(self.access.as_deref()?).ok()
    }

    pub(super) fn heads(&self) -> Vec<ChangeHash> {
        self.heads
            .iter()
            .filter_map(|hash| hex::decode(hash).ok()?.try_into().ok())
            .collect()
    }

    pub(super) fn set_heads(&mut self, mut heads: Vec<ChangeHash>) {
        heads.sort();
        self.heads = heads.iter().map(hex::encode).collect();
    }

    /// `heads` の文書を、すべて送ってあるか
    pub(super) fn has_sent(&self, mut heads: Vec<ChangeHash>) -> bool {
        heads.sort();
        self.is_sent && self.heads() == heads
    }
}

impl ServerState {
    /// サーバの今の方式と目標を覚える。`readable` へは、同意があるときだけ従う
    pub(super) fn note_modes(&mut self, content: ContentMode, target: ContentMode) {
        self.target = Some(target);
        if content == ContentMode::Sealed || self.accepts_readable {
            self.content = Some(content);
        }
        if content == target {
            // 変更が済んだか、取りやめになった。次に変えるときは、もう一度聞く
            self.accepts_readable = false;
        }
    }

    /// 自分の中身を運営者に見せてよいか
    pub(super) fn may_reveal(&self) -> bool {
        self.accepts_readable || self.content == Some(ContentMode::Readable)
    }

    /// 運営者が中身を読める方式に変えようとしていて、利用者がまだ同意していない
    pub(super) fn asks_to_read(&self) -> bool {
        self.target == Some(ContentMode::Readable) && !self.may_reveal()
    }

    /// 運営者には中身が読めないか。読める置き場が 1 つでもあれば `false`
    pub(super) fn hides_content(&self) -> Option<bool> {
        let has_readable = self
            .spaces
            .values()
            .filter_map(SpaceState::access)
            .any(|list| list.access.content == ContentMode::Readable);
        self.content.map(|_| !self.may_reveal() && !has_readable)
    }

    /// 壊れていれば、初めからにする
    pub(super) fn load(
        automerge_dir: &Path,
        device_id: &DeviceId,
    ) -> Result<Self, RepositoryError> {
        match read(&state_file(automerge_dir, device_id)) {
            Ok(state) => Ok(state.unwrap_or_default()),
            Err(RepositoryError::ConversionError(error)) => {
                tracing::warn!(%error, "forgot what was received from the server");
                Ok(Self::default())
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn save(
        &self,
        automerge_dir: &Path,
        device_id: &DeviceId,
    ) -> Result<(), RepositoryError> {
        write(&state_file(automerge_dir, device_id), self)
    }

    pub(super) fn remove(
        automerge_dir: &Path,
        device_id: &DeviceId,
    ) -> Result<(), RepositoryError> {
        remove(&state_file(automerge_dir, device_id))
    }
}

pub(super) fn pending_join(automerge_dir: &Path) -> Result<Option<PendingJoin>, RepositoryError> {
    read(&pending_file(automerge_dir))
}

pub(super) fn set_pending_join(
    automerge_dir: &Path,
    pending: Option<&PendingJoin>,
) -> Result<(), RepositoryError> {
    let path = pending_file(automerge_dir);
    match pending {
        Some(pending) => write(&path, pending),
        None => remove(&path),
    }
}

/// `documents`（ファイル名）の荷を、どのサーバからも次の同期で初めから受け取り直させる
pub(crate) fn forget_received(
    automerge_dir: &Path,
    documents: &HashSet<String>,
) -> Result<(), RepositoryError> {
    if documents.is_empty() {
        return Ok(());
    }
    let entries = match fs::read_dir(servers_dir(automerge_dir)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io(error)),
    };
    for entry in entries {
        let path = entry.map_err(io)?.path();
        let device_id = path
            .file_name()
            .and_then(|name| name.to_str()?.strip_suffix(".json"))
            .and_then(|id| DeviceId::try_from_str(id).ok());
        let Some(device_id) = device_id else {
            continue;
        };
        let mut state = ServerState::load(automerge_dir, &device_id)?;
        for space in state.spaces.values_mut() {
            if documents.contains(&space.document) {
                space.received = 0;
            }
        }
        state.save(automerge_dir, &device_id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_opens_up_only_with_consent() {
        use ContentMode::{Readable, Sealed};

        let mut state = ServerState {
            content: Some(Sealed),
            ..ServerState::default()
        };
        // 命令の前も後も、同意するまでは変えない
        for now in [Sealed, Readable] {
            state.note_modes(now, Readable);
            assert_eq!(state.content, Some(Sealed));
            assert!(state.asks_to_read() && !state.may_reveal());
        }
        state.accepts_readable = true;
        assert!(!state.asks_to_read() && state.may_reveal());
        assert_eq!(state.hides_content(), Some(false));
        state.note_modes(Readable, Readable);
        assert_eq!(state.content, Some(Readable));
        // 読めなくする方は、聞かずに従う
        state.note_modes(Readable, Sealed);
        assert_eq!(state.content, Some(Readable));
        state.note_modes(Sealed, Sealed);
        assert_eq!((state.content, state.may_reveal()), (Some(Sealed), false));
        // 取りやめになった同意は、次の変更には使わない
        state.note_modes(Sealed, Readable);
        state.accepts_readable = true;
        state.note_modes(Sealed, Sealed);
        assert!(!state.may_reveal());
    }
}
