//! サーバから届いた荷を、同期フォルダの相手の端末と同じ形に並べる

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use automerge::{Automerge, Change};
use flequit_infrastructure_automerge::infrastructure::document::Document;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::infrastructure::json::read::read_map;
use flequit_infrastructure_automerge::signatures::{
    KeyId, SignatureLog, SignatureRecord, SignedDocumentId, signatures_dir,
};
use flequit_model::types::id_types::ProjectId;
use flequit_sync::api::ReceivedItem;
use flequit_sync::{ItemBody, KeyRing, decode_changes};
use flequit_types::errors::repository_error::RepositoryError;

use crate::folder_sync::write_atomic;

/// 1 つの置き場から受け取ったもの
#[derive(Default)]
pub(super) struct Received {
    pub changes: Vec<Vec<u8>>,
    records: BTreeMap<KeyId, BTreeMap<u64, SignatureRecord>>,
    /// 受け取った最後の通し番号
    pub last: u64,
}

impl Received {
    /// 通し番号 `seq` まで受け取ってあるところから始める
    pub(super) fn after(seq: u64) -> Self {
        Self {
            last: seq,
            ..Self::default()
        }
    }

    /// 荷を足す。`ring` は封をした置き場の鍵。文書や記録と合わない荷と、開かない荷は使わない
    pub(super) fn add(
        &mut self,
        doc: SignedDocumentId,
        received: &ReceivedItem,
        ring: Option<&KeyRing>,
    ) {
        self.last = received.seq;
        let item = received.item.parse().and_then(|item| match ring {
            Some(ring) => ring.unseal(item),
            None => Ok(item),
        });
        let item = match item {
            Ok(item) if item.record.doc == doc && item.check_readable().is_ok() => item,
            _ => {
                tracing::warn!(seq = received.seq, "ignored a malformed item");
                return;
            }
        };
        let ItemBody::Readable(bytes) = &item.body else {
            return;
        };
        if let Ok(changes) = decode_changes(bytes) {
            self.changes.extend(changes.into_iter().map(<[u8]>::to_vec));
        }
        self.records
            .entry(item.record.key)
            .or_default()
            .insert(item.record.seq, item.record);
    }

    /// まだ知らないプロジェクトの ID を、中身から読む。文書 ID と合わなければ `None`
    pub(super) fn project_id(&self, doc: SignedDocumentId) -> Option<ProjectId> {
        let changes = self
            .changes
            .iter()
            .filter_map(|bytes| Change::from_bytes(bytes.clone()).ok());
        let mut content = Automerge::new();
        content.apply_changes(changes).ok()?;
        let root = read_map(&content, &automerge::ROOT);
        let id = ProjectId::try_from_str(root.get("id")?.as_str()?).ok()?;
        let filename = DocumentType::Project(id).filename();
        (SignedDocumentId::for_filename(&filename) == doc).then_some(id)
    }

    /// 手元の記録との間に抜けがあるか。あれば初めから受け取り直す
    pub(super) fn has_gap(
        &self,
        automerge_dir: &Path,
        doc_type: &DocumentType,
    ) -> Result<bool, RepositoryError> {
        let dir = signatures_dir(automerge_dir, &doc_type.filename());
        for (key, records) in &self.records {
            let known = read_log(&SignatureLog::new(&dir, *key))?.len() as u64;
            if records.keys().next().is_some_and(|first| *first > known) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `peer` に、手元の文書と、手元の記録に届いた記録を続けたものを書く
    pub(super) fn write(
        &self,
        document: &Document,
        automerge_dir: &Path,
        peer: &Path,
    ) -> Result<(), RepositoryError> {
        let filename = document.doc_type.filename();
        write_atomic(&peer.join(&filename), &document.save_bytes())?;
        let local = signatures_dir(automerge_dir, &filename);
        let incoming = signatures_dir(peer, &filename);
        for (key, records) in &self.records {
            let known = SignatureLog::new(&local, *key);
            let first = read_log(&known)?.len() as u64;
            let mut text = match fs::read_to_string(&known.path) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(error) => return Err(RepositoryError::IOError(error.to_string())),
            };
            // 番号の抜けの手前まで
            let following = (first..).zip(records.range(first..));
            for (_, (_, record)) in following.take_while(|(next, (seq, _))| next == *seq) {
                text.push_str(&record.to_json_line());
                text.push('\n');
            }
            write_atomic(&SignatureLog::new(&incoming, *key).path, text.as_bytes())?;
        }
        Ok(())
    }
}

fn read_log(log: &SignatureLog) -> Result<Vec<SignatureRecord>, RepositoryError> {
    log.read()
        .map_err(|e| RepositoryError::IOError(e.to_string()))
}
