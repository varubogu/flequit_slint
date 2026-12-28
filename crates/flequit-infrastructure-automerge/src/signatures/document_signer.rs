//! 同期キューのワーカーが Automerge の文書へ反映した変更に、この端末の鍵で署名する
//!
//! 1. 反映の前に、その文書の自分の記録がまだ無ければ、今の先頭（heads）を `adopt` で引き受ける
//! 2. 反映の前後の先頭の差（この反映で作った変更）を `changes` の記録として追記する
//!
//! 追記に失敗した変更はメモリに残し、同じ文書の次の反映で一緒に書く（再起動すると失われ、その変更は
//! 署名の無いままになる。エラーとして記録する）。鍵が有効でない間は何もしない。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use automerge::{Automerge, ObjType, ROOT, ReadDoc, Value};
use flequit_model::types::id_types::UserId;
use serde_json::Value as Json;

use super::SignatureError;
use super::keys::SecretKey;
use super::log::{SignatureLog, SignatureWriter, signatures_dir};
use super::record::{ChangeHash, RecordKind, SignatureRecord, SignedDocumentId};
use crate::infrastructure::document::Document;
use crate::infrastructure::document_manager::DocumentType;
use crate::infrastructure::json::read::read_map_at;

/// 署名に使うこの端末の鍵。起動後にアプリが資格情報ストアから読んで有効にする
#[derive(Clone, Debug, Default)]
pub struct SigningState {
    key: Arc<RwLock<Option<Arc<SecretKey>>>>,
    /// 追記に失敗して、次の反映で書き直す変更（文書のファイル名ごと）
    pending: Arc<Mutex<HashMap<String, Vec<ChangeHash>>>>,
}

impl SigningState {
    pub fn activate(&self, key: SecretKey) {
        *self.key.write().expect("signing key lock poisoned") = Some(Arc::new(key));
    }

    pub fn deactivate(&self) {
        *self.key.write().expect("signing key lock poisoned") = None;
    }

    pub fn key(&self) -> Option<Arc<SecretKey>> {
        self.key.read().expect("signing key lock poisoned").clone()
    }

    /// 反映の前に呼ぶ。署名する文書なら、反映前の先頭を返す（反映後に差を取るため）
    pub fn before_apply(&self, document: &Document) -> Option<Vec<ChangeHash>> {
        let key = self.key()?;
        if !is_signable(&document.doc_type) {
            return None;
        }
        let heads = document.heads();
        if let Err(error) = adopt_if_first(&key, document, &heads) {
            tracing::error!(document = %document.doc_type.filename(), %error, "could not record the adoption of earlier changes");
        }
        Some(heads)
    }

    /// 他の端末へ渡す前に呼ぶ。この鍵の記録がまだ無い文書なら、今の先頭を引き受ける
    /// （署名の鍵を作る前に書いた変更を、署名付きで渡せるようにする）
    pub fn ensure_adopted(&self, document: &Document) {
        let Some(key) = self.key() else {
            return;
        };
        if !is_signable(&document.doc_type) {
            return;
        }
        if let Err(error) = adopt_if_first(&key, document, &document.heads()) {
            tracing::error!(document = %document.doc_type.filename(), %error, "could not record the adoption of earlier changes");
        }
    }

    /// 所有者の端末が、共有しているプロジェクトを他の端末へ渡す前に呼ぶ。この鍵の最後の引き受けの後に
    /// 所有者かメンバーが変わっていれば、今の先頭を引き受け直す
    ///
    /// 後から参加する人は、前の所有者の鍵や、外れたメンバーの当時の役割を手元の情報だけでは
    /// 確かめられない。取り込みを終えている所有者が、そこまでの履歴を保証する
    pub fn ensure_adopted_by_owner(&self, document: &Document, user: &UserId) {
        let Some(key) = self.key() else {
            return;
        };
        if !matches!(document.doc_type, DocumentType::Project(_)) {
            return;
        }
        if let Err(error) = adopt_as_owner(&key, document, user) {
            tracing::error!(document = %document.doc_type.filename(), %error, "could not record the owner's adoption");
        }
    }

    /// 反映の後に呼ぶ。`before` は [`Self::before_apply`] の戻り値
    pub fn after_apply(&self, document: &Document, before: Option<Vec<ChangeHash>>) {
        let (Some(before), Some(key)) = (before, self.key()) else {
            return;
        };
        let filename = document.doc_type.filename();
        let mut hashes = self
            .pending
            .lock()
            .expect("pending signatures lock poisoned")
            .remove(&filename)
            .unwrap_or_default();
        hashes.extend(document.changes_after(&before));
        if hashes.is_empty() {
            return;
        }
        let dir = signatures_dir(&document.base_path, &filename);
        let doc = document.signed_id();
        if let Err(error) = SignatureWriter::new(&key, doc, &dir).append_changes(hashes.clone()) {
            tracing::error!(document = %filename, %error, count = hashes.len(), "could not sign changes; will retry with the next change to this document");
            self.pending
                .lock()
                .expect("pending signatures lock poisoned")
                .insert(filename, hashes);
        }
    }
}

/// 署名する文書: 他の端末や他の人と同期するもの。端末に閉じる文書（①、設定）には付けない
pub fn is_signable(doc_type: &DocumentType) -> bool {
    matches!(
        doc_type,
        DocumentType::Project(_) | DocumentType::Profile(_) | DocumentType::Preferences(_)
    )
}

/// この鍵の記録がまだ無い文書なら、今の先頭を引き受ける
fn adopt_if_first(
    key: &SecretKey,
    document: &Document,
    heads: &[ChangeHash],
) -> Result<Option<SignatureRecord>, SignatureError> {
    let dir = signatures_dir(&document.base_path, &document.doc_type.filename());
    let log = SignatureLog::new(&dir, key.key_id());
    if !log.read()?.is_empty() || log.path.exists() {
        return Ok(None);
    }
    SignatureWriter::new(key, document.signed_id(), &dir)
        .append_adopt(heads.to_vec())
        .map(Some)
}

fn adopt_as_owner(
    key: &SecretKey,
    document: &Document,
    user: &UserId,
) -> Result<(), SignatureError> {
    let heads = document.heads();
    let at = |heads: &[ChangeHash]| document.handle.with_doc(|doc| Membership::at(doc, heads));
    let now = at(&heads);
    if !now.is_owned_by(user) || !now.has_members() {
        return Ok(()); // 所有者でないか、誰とも共有したことがない
    }
    let dir = signatures_dir(&document.base_path, &document.doc_type.filename());
    let adopted = SignatureLog::new(&dir, key.key_id())
        .read()?
        .into_iter()
        .rev()
        .find(|record| record.kind == RecordKind::Adopt)
        .map(|record| at(&record.hashes));
    if adopted.as_ref() != Some(&now) {
        SignatureWriter::new(key, document.signed_id(), &dir).append_adopt(heads)?;
    }
    Ok(())
}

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

impl Document {
    /// 今の先頭（heads）
    pub fn heads(&self) -> Vec<ChangeHash> {
        self.handle
            .with_doc(|doc| doc.get_heads().into_iter().map(|hash| hash.0).collect())
    }

    /// `heads` の後にできた変更（`heads` の祖先でないもの）のハッシュ。依存の順
    pub fn changes_after(&self, heads: &[ChangeHash]) -> Vec<ChangeHash> {
        let heads: Vec<automerge::ChangeHash> = heads
            .iter()
            .map(|hash| automerge::ChangeHash(*hash))
            .collect();
        self.handle.with_doc(|doc| {
            doc.get_changes(&heads)
                .into_iter()
                .map(|change| change.hash().0)
                .collect()
        })
    }

    /// `hashes` の変更がすべてあるか
    pub fn has_changes(&self, hashes: &[ChangeHash]) -> bool {
        self.handle.with_doc(|doc| {
            hashes.iter().all(|hash| {
                doc.get_change_by_hash(&automerge::ChangeHash(*hash))
                    .is_some()
            })
        })
    }

    /// 変更の生のバイト列。無いものがあれば `None`
    pub fn raw_changes(&self, hashes: &[ChangeHash]) -> Option<Vec<Vec<u8>>> {
        self.handle.with_doc(|doc| {
            hashes
                .iter()
                .map(|hash| {
                    doc.get_change_by_hash(&automerge::ChangeHash(*hash))
                        .map(|change| change.raw_bytes().to_vec())
                })
                .collect()
        })
    }

    /// 署名の記録に書く文書 ID
    ///
    /// Automerge-Repo の文書 ID は、作った直後は乱数、読み直すとファイル名から作った値になり、
    /// 同じ文書でも起動のたびに変わりうる。署名がそのたびに無効にならないよう、ファイル名から
    /// 決まる値（[`SignedDocumentId::for_filename`]）を使う。どの端末でも同じ文書なら同じ値になる
    pub fn signed_id(&self) -> SignedDocumentId {
        SignedDocumentId::for_filename(&self.doc_type.filename())
    }
}
