//! 他の端末から届いた文書の変更を、署名で確かめてから取り込む
//!
//! `change-signatures.md`「取り込むとき」の手順を行う。記録の鎖・署名・鍵の一覧（1〜3）はここで確かめ、
//! 変更の作成者と役割（4）は呼び出し側が `accept` で判断する（変更の中身とプロジェクトのメンバーを
//! 知っているのは呼び出し側のため）。どれかを満たさない変更と、それに依存する変更は取り込まずに隔離する（5）。
//!
//! 判定は [`verify_incoming`] にあり、ファイルに触れない。端末は [`Document::import_verified`] から、
//! 同期サーバは荷から文書を組み立てるときに使う。

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use automerge::{Automerge, Change};
use serde_json::Value as Json;

use super::SignatureError;
use super::key_list::KeyList;
use super::log::{SignatureLog, signatures_dir};
use super::record::ChangeHash;
use super::replay::Replay;
use super::verify::{Authentication, ChangeClaim, authenticate};
use crate::infrastructure::document::Document;
use crate::infrastructure::json::read::read_map;

/// 届いた変更 1 つと、それについて署名から言えること
#[derive(Clone, Debug)]
pub struct IncomingChange<'a> {
    pub hash: ChangeHash,
    /// この変更を書いたと署名で名乗っている②
    pub claims: Vec<ChangeClaim>,
    /// この変更を（署名の導入前の変更として）引き受けた②。所有者のものかは `accept` で確かめる
    pub adopted_by: Vec<ChangeClaim>,
    /// 引き受けた時点（引き受けた先頭）の文書の中身。`adopted_by` と同じ順
    pub adopted_states: Vec<&'a Json>,
    /// 依存先（deps）の時点の文書の中身
    pub before: &'a Json,
    /// 依存先にこの変更を加えた時点の文書の中身
    pub after: &'a Json,
    /// 取り込む前の、手元の文書の中身（隔離した変更を、承認などの後に確かめ直すため）
    pub current: &'a Json,
}

/// 取り込まなかった変更
#[derive(Clone, Debug)]
pub struct QuarantinedChange {
    pub hash: ChangeHash,
    pub reason: QuarantineReason,
    /// 変更の生のバイト列（確かめ直すために残す）
    pub bytes: Vec<u8>,
}

/// 取り込まなかった理由
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QuarantineReason {
    /// 有効な署名も引き受けも無い
    Unsigned,
    /// 署名はあるが、`accept` が認めなかった（作成者や役割が合わない）
    Rejected,
    /// 依存する変更が取り込めない
    MissingDependency,
}

/// 取り込みの結果
#[derive(Clone, Debug, Default)]
pub struct ImportReport {
    pub applied: Vec<ChangeHash>,
    pub quarantined: Vec<QuarantinedChange>,
}

impl Document {
    /// 文書の保存形（Automerge のバイト列）。他の端末へ渡す形
    pub fn save_bytes(&self) -> Vec<u8> {
        self.handle.with_doc(|doc| doc.save())
    }

    /// 別の端末の同じ文書（`incoming`、その署名の記録のディレクトリ `incoming_signatures`）から、
    /// 確かめられた変更だけを取り込む
    ///
    /// - 変更は依存の順に見て、依存先がすでにあるか今回取り込むものだけを候補にする
    /// - 署名（`changes`）か引き受け（`adopt`）があり、`accept` が認めたものだけを取り込む
    /// - 取り込んだ後、届いた記録のうち手元の記録の続きになっているものを手元へ写す
    pub fn import_verified(
        &self,
        incoming: &[u8],
        incoming_signatures: &Path,
        key_lists: &[KeyList],
        accept: impl Fn(&IncomingChange<'_>) -> bool,
    ) -> Result<ImportReport, SignatureError> {
        let incoming = Automerge::load(incoming)
            .map_err(|e| SignatureError::Malformed(format!("incoming document: {e}")))?;
        let local_signatures = signatures_dir(&self.base_path, &self.doc_type.filename());

        // 定期の同期ではほとんどの場合新しい変更が無い。履歴の時点を読む重い確認をせずに済ませる
        let has_new = self.handle.with_doc(|local| {
            incoming
                .get_changes_meta(&[])
                .iter()
                .any(|change| local.get_change_meta_by_hash(&change.hash).is_none())
        });
        if !has_new {
            copy_extending_logs(incoming_signatures, &local_signatures)?;
            return Ok(ImportReport::default());
        }

        let mut logs = Vec::new();
        for dir in [incoming_signatures, local_signatures.as_path()] {
            for log in SignatureLog::list(dir)? {
                logs.push((log.key, log.read()?));
            }
        }
        let authentication = authenticate(self.signed_id(), &logs, key_lists);

        let (report, to_apply) = self
            .handle
            .with_doc(|local| verify_incoming(local, &incoming, &authentication, accept));

        if !to_apply.is_empty() {
            self.handle
                .with_doc_mut(|doc| doc.apply_changes(to_apply))
                .map_err(|e| SignatureError::Malformed(format!("could not apply changes: {e}")))?;
        }
        copy_extending_logs(incoming_signatures, &local_signatures)?;
        if !report.quarantined.is_empty() {
            tracing::warn!(
                document = %self.doc_type.filename(),
                quarantined = report.quarantined.len(),
                applied = report.applied.len(),
                "some incoming changes could not be verified and were not merged"
            );
        }
        Ok(report)
    }
}

/// `incoming` にあって `local` に無い変更のうち、確かめられたものを依存の順に返す
///
/// `incoming` は `local` の変更をすべて含んでいること。何も書き換えないので、返した変更は呼び出し側で足す。
pub fn verify_incoming(
    local: &Automerge,
    incoming: &Automerge,
    authentication: &Authentication,
    accept: impl Fn(&IncomingChange<'_>) -> bool,
) -> (ImportReport, Vec<Change>) {
    let changes = incoming.get_changes(&[]);
    let known: HashSet<ChangeHash> = local
        .get_changes_meta(&[])
        .into_iter()
        .map(|change| change.hash.0)
        .collect();
    let mut replay = Replay::new(&changes, local);

    // 引き受けた先頭とその祖先（自分を含む）
    let mut adopted: Vec<(HashSet<ChangeHash>, ChangeClaim, Json)> = Vec::new();
    for (heads, claim) in &authentication.adopted {
        let heads: Vec<automerge::ChangeHash> = heads
            .iter()
            .map(|hash| automerge::ChangeHash(*hash))
            .collect();
        let Some(state) = replay.state_at(&heads) else {
            // 引き受けた先の変更が、まだ届いていない
            continue;
        };
        let after: HashSet<ChangeHash> = incoming
            .get_changes_meta(&heads)
            .into_iter()
            .map(|change| change.hash.0)
            .collect();
        let ancestors = changes
            .iter()
            .map(|change| change.hash().0)
            .filter(|hash| !after.contains(hash))
            .collect();
        adopted.push((ancestors, *claim, state));
    }

    let mut report = ImportReport::default();
    let mut accepted: HashSet<ChangeHash> = HashSet::new();
    let mut to_apply = Vec::new();
    let current = read_map(local, &automerge::ROOT);
    for change in &changes {
        let hash = change.hash().0;
        if known.contains(&hash) {
            continue;
        }
        let deps_ok = change
            .deps()
            .iter()
            .all(|dep| accepted.contains(&dep.0) || known.contains(&dep.0));
        let claims = authentication
            .claims
            .get(&hash)
            .cloned()
            .unwrap_or_default();
        let (adopted_by, adopted_states): (Vec<ChangeClaim>, Vec<&Json>) = adopted
            .iter()
            .filter(|(ancestors, _, _)| ancestors.contains(&hash))
            .map(|(_, claim, state)| (*claim, state))
            .unzip();
        let reason = if !deps_ok {
            Some(QuarantineReason::MissingDependency)
        } else if claims.is_empty() && adopted_by.is_empty() {
            Some(QuarantineReason::Unsigned)
        } else {
            let is_accepted = replay.step(change).is_some_and(|(before, after)| {
                accept(&IncomingChange {
                    hash,
                    claims,
                    adopted_by,
                    adopted_states,
                    before,
                    after,
                    current: &current,
                })
            });
            (!is_accepted).then_some(QuarantineReason::Rejected)
        };
        match reason {
            Some(reason) => report.quarantined.push(QuarantinedChange {
                hash,
                reason,
                bytes: change.raw_bytes().to_vec(),
            }),
            None => {
                accepted.insert(hash);
                report.applied.push(hash);
                to_apply.push(change.clone());
            }
        }
    }
    (report, to_apply)
}

/// 届いた記録のファイルのうち、手元のファイルの続き（手元がその先頭部分）になっているものを写す。
/// 食い違うファイルは写さない（どちらかが書き換えられている）
fn copy_extending_logs(from: &Path, to: &Path) -> Result<(), SignatureError> {
    for incoming in SignatureLog::list(from)? {
        let incoming_text = fs::read_to_string(&incoming.path)?;
        let local = SignatureLog::new(to, incoming.key);
        let local_text = match fs::read_to_string(&local.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        if incoming_text.len() > local_text.len() && incoming_text.starts_with(&local_text) {
            fs::create_dir_all(to)?;
            fs::write(&local.path, incoming_text)?;
        } else if !incoming_text.starts_with(&local_text) && !local_text.starts_with(&incoming_text)
        {
            tracing::warn!(key = %incoming.key.fingerprint(), "incoming signature log diverges from the local copy; kept the local one");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use flequit_model::types::id_types::{ProjectId, UserId};
    use tempfile::TempDir;

    use super::*;
    use crate::infrastructure::document_manager::{DocumentManager, DocumentType};
    use crate::signatures::{KeyEntry, KeyRole, SecretKey, SigningState};

    struct Device {
        user: UserId,
        recovery: SecretKey,
        signing: SigningState,
        device_key_id: crate::signatures::KeyId,
        entries: Vec<KeyEntry>,
    }

    fn device() -> Device {
        let user = UserId::new();
        let recovery = SecretKey::generate();
        let key = SecretKey::generate();
        let entries = vec![
            KeyEntry::root(user, &recovery),
            KeyEntry::add(user, KeyRole::Device, key.public_key(), &recovery),
        ];
        let device_key_id = key.key_id();
        let signing = SigningState::default();
        signing.activate(key);
        Device {
            user,
            recovery,
            signing,
            device_key_id,
            entries,
        }
    }

    impl Device {
        fn list(&self) -> KeyList {
            KeyList::evaluate(self.user, self.recovery.key_id(), &self.entries)
        }
    }

    /// 同期キューのワーカーと同じく、反映の前後で署名する
    async fn signed_write(signing: &SigningState, document: &Document, key: &str, value: i64) {
        let before = signing.before_apply(document);
        document.save_data(key, &value).await.unwrap();
        signing.after_apply(document, before);
    }

    async fn open(dir: &Path, doc_type: &DocumentType) -> (DocumentManager, Document) {
        let mut manager = DocumentManager::new(dir).unwrap();
        let document = manager.get_or_create(doc_type).await.unwrap();
        (manager, document)
    }

    fn close(manager: DocumentManager) {
        assert!(manager.stop_handle().stop(Duration::from_secs(5)));
    }

    /// A の端末で書いた文書を B の端末へ写した状態から始める（同じ文書 ID を持つため）
    async fn shared_start(a_dir: &Path, b_dir: &Path, doc_type: &DocumentType, alice: &Device) {
        let (manager, document) = open(a_dir, doc_type).await;
        signed_write(&alice.signing, &document, "x", 1).await;
        close(manager);
        let name = doc_type.filename();
        fs::copy(a_dir.join(&name), b_dir.join(&name)).unwrap();
    }

    #[tokio::test]
    async fn signed_changes_are_merged_and_unsigned_ones_are_held_back() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let doc_type = DocumentType::Project(ProjectId::new());
        let alice = device();
        shared_start(a.path(), b.path(), &doc_type, &alice).await;

        let (manager, document) = open(a.path(), &doc_type).await;
        signed_write(&alice.signing, &document, "y", 2).await;
        // 署名の無い変更（記録を通さずに文書を書き換えた）と、それに依存する署名付きの変更
        document.save_data("z", &3i64).await.unwrap();
        signed_write(&alice.signing, &document, "w", 4).await;
        let bytes = document.save_bytes();
        let signatures = signatures_dir(a.path(), &doc_type.filename());
        close(manager);

        let (manager, local) = open(b.path(), &doc_type).await;
        let report = local
            .import_verified(&bytes, &signatures, &[alice.list()], |change| {
                change.claims.iter().any(|claim| claim.user == alice.user)
                    || change
                        .adopted_by
                        .iter()
                        .any(|claim| claim.user == alice.user)
            })
            .unwrap();

        assert_eq!(local.load_data::<i64>("y").await.unwrap(), Some(2));
        assert_eq!(
            local.load_data::<i64>("z").await.unwrap(),
            None,
            "the unsigned change stays out"
        );
        assert_eq!(
            local.load_data::<i64>("w").await.unwrap(),
            None,
            "a change built on it stays out too"
        );
        let reasons: Vec<QuarantineReason> = report
            .quarantined
            .iter()
            .map(|change| change.reason)
            .collect();
        assert_eq!(
            reasons,
            [
                QuarantineReason::Unsigned,
                QuarantineReason::MissingDependency
            ]
        );
        assert!(
            SignatureLog::new(
                &signatures_dir(b.path(), &doc_type.filename()),
                alice.device_key_id
            )
            .path
            .exists(),
            "the proof travels with the merged changes"
        );
        close(manager);
    }

    #[tokio::test]
    async fn changes_signed_by_a_key_outside_the_known_lists_are_held_back() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let doc_type = DocumentType::Project(ProjectId::new());
        let alice = device();
        let mallory = device();
        shared_start(a.path(), b.path(), &doc_type, &alice).await;

        let (manager, document) = open(a.path(), &doc_type).await;
        signed_write(&mallory.signing, &document, "y", 2).await;
        let bytes = document.save_bytes();
        let signatures = signatures_dir(a.path(), &doc_type.filename());
        close(manager);

        let (manager, local) = open(b.path(), &doc_type).await;
        let report = local
            .import_verified(&bytes, &signatures, &[alice.list()], |_| true)
            .unwrap();
        assert!(report.applied.is_empty());
        assert_eq!(report.quarantined.len(), 1);
        assert_eq!(local.load_data::<i64>("y").await.unwrap(), None);
        close(manager);
    }

    #[tokio::test]
    async fn the_caller_can_refuse_a_validly_signed_change() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let doc_type = DocumentType::Project(ProjectId::new());
        let alice = device();
        shared_start(a.path(), b.path(), &doc_type, &alice).await;

        let (manager, document) = open(a.path(), &doc_type).await;
        signed_write(&alice.signing, &document, "y", 2).await;
        let bytes = document.save_bytes();
        let signatures = signatures_dir(a.path(), &doc_type.filename());
        close(manager);

        let (manager, local) = open(b.path(), &doc_type).await;
        // 例: その②がプロジェクトの閲覧者で、書く役割を持たない
        let report = local
            .import_verified(&bytes, &signatures, &[alice.list()], |_| false)
            .unwrap();
        assert_eq!(report.quarantined[0].reason, QuarantineReason::Rejected);
        close(manager);
    }

    #[test]
    fn documents_kept_on_the_device_are_not_signed() {
        assert!(!crate::signatures::is_signable(&DocumentType::Account));
        assert!(!crate::signatures::is_signable(&DocumentType::Settings));
        assert!(crate::signatures::is_signable(&DocumentType::Profile(
            UserId::new()
        )));
    }
}
