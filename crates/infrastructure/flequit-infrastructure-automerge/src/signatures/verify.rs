//! 届いた変更を、どの②のどの鍵が書いたかを確かめる
//!
//! ここで決めるのは「署名の記録から言えること」まで（`change-signatures.md`「取り込むとき」の 1〜3）。
//! 変更の作成者（`updated_by`）がその②か、その②がその時点で書ける役割か（4）と、満たさない変更の隔離（5）は、
//! 変更の中身と依存関係を見られる取り込みの処理で行う。

use std::collections::HashMap;

use flequit_model::types::id_types::UserId;

use super::key_list::{KeyList, KeyRole};
use super::keys::KeyId;
use super::log::valid_prefix;
use super::record::{ChangeHash, RecordKind, SignatureRecord, SignedDocumentId};

/// ある変更を「書いた」と署名で名乗っている②と鍵
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ChangeClaim {
    pub user: UserId,
    pub key: KeyId,
    pub role: KeyRole,
}

/// 1 つの文書の署名の記録を確かめた結果
#[derive(Debug, Default)]
pub struct Authentication {
    /// 変更のハッシュごとの名乗り。複数あり得る（同じ公開鍵を別の②が自分の一覧に入れた等）。
    /// 取り込む側は、変更の作成者と一致する名乗りがあるかを確かめる
    pub claims: HashMap<ChangeHash, Vec<ChangeClaim>>,
    /// 署名の導入前の変更の引き受け。先頭（heads）とその祖先を、名乗った②が引き受けたことになる。
    /// その②がプロジェクトの所有者かは取り込む側が確かめる
    pub adopted: Vec<(Vec<ChangeHash>, ChangeClaim)>,
}

impl Authentication {
    /// `hash` の変更を、`user` が書いたと署名で言えるか
    pub fn is_signed_by(&self, hash: &ChangeHash, user: &UserId) -> bool {
        self.claims
            .get(hash)
            .is_some_and(|claims| claims.iter().any(|claim| claim.user == *user))
    }
}

/// 文書 `doc` の記録（鍵ごと）を、各②の鍵の一覧で確かめる
///
/// 各ファイルは鎖として正しく続いている所までを使い（[`valid_prefix`]）、その中でも
/// 鍵の一覧がその連番を認める記録（失効の `cutoff` 以内）だけを使う。
pub fn authenticate(
    doc: SignedDocumentId,
    logs: &[(KeyId, Vec<SignatureRecord>)],
    key_lists: &[KeyList],
) -> Authentication {
    let mut result = Authentication::default();
    for (key, records) in logs {
        for list in key_lists {
            let Some(valid) = list.key(key) else {
                continue;
            };
            let chain = valid_prefix(records, &valid.public_key, doc);
            for record in chain {
                if !list.allows(key, doc, record.seq) {
                    // 失効の後ろは、鎖が続いていても使わない
                    break;
                }
                let claim = ChangeClaim {
                    user: list.user,
                    key: *key,
                    role: valid.role,
                };
                match record.kind {
                    RecordKind::Changes => {
                        for hash in &record.hashes {
                            let claims = result.claims.entry(*hash).or_default();
                            if !claims.contains(&claim) {
                                claims.push(claim);
                            }
                        }
                    }
                    RecordKind::Adopt => result.adopted.push((record.hashes.clone(), claim)),
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use tempfile::TempDir;

    use super::*;
    use crate::signatures::{KeyEntry, SecretKey, SignatureLog, SignatureWriter};

    const DOC: SignedDocumentId = SignedDocumentId([5; 16]);

    struct Person {
        user: UserId,
        recovery: SecretKey,
        device: SecretKey,
        entries: Vec<KeyEntry>,
    }

    fn person() -> Person {
        let user = UserId::new();
        let recovery = SecretKey::generate();
        let device = SecretKey::generate();
        let entries = vec![
            KeyEntry::root(user, &recovery),
            KeyEntry::add(user, KeyRole::Device, device.public_key(), &recovery),
        ];
        Person {
            user,
            recovery,
            device,
            entries,
        }
    }

    impl Person {
        fn list(&self) -> KeyList {
            KeyList::evaluate(self.user, self.recovery.key_id(), &self.entries)
        }
    }

    fn read_all(dir: &std::path::Path) -> Vec<(KeyId, Vec<SignatureRecord>)> {
        SignatureLog::list(dir)
            .unwrap()
            .into_iter()
            .map(|log| (log.key, log.read().unwrap()))
            .collect()
    }

    #[test]
    fn each_change_is_attributed_to_the_user_whose_device_signed_it() {
        let temp = TempDir::new().unwrap();
        let alice = person();
        let bob = person();
        SignatureWriter::new(&alice.device, DOC, temp.path())
            .append_changes(vec![[1; 32]])
            .unwrap();
        SignatureWriter::new(&bob.device, DOC, temp.path())
            .append_changes(vec![[2; 32]])
            .unwrap();

        let result = authenticate(DOC, &read_all(temp.path()), &[alice.list(), bob.list()]);
        assert!(result.is_signed_by(&[1; 32], &alice.user));
        assert!(
            !result.is_signed_by(&[1; 32], &bob.user),
            "Bob cannot pass as the author of Alice's change"
        );
        assert!(result.is_signed_by(&[2; 32], &bob.user));
        assert!(
            !result.is_signed_by(&[3; 32], &alice.user),
            "an unsigned change has no author"
        );
    }

    #[test]
    fn a_key_outside_every_key_list_proves_nothing() {
        let temp = TempDir::new().unwrap();
        let alice = person();
        let impostor = SecretKey::generate();
        SignatureWriter::new(&impostor, DOC, temp.path())
            .append_changes(vec![[1; 32]])
            .unwrap();
        let result = authenticate(DOC, &read_all(temp.path()), &[alice.list()]);
        assert!(result.claims.is_empty());
    }

    #[test]
    fn records_after_the_revocation_cutoff_are_not_used() {
        let temp = TempDir::new().unwrap();
        let mut alice = person();
        let writer = SignatureWriter::new(&alice.device, DOC, temp.path());
        for n in 0..3u8 {
            writer.append_changes(vec![[n; 32]]).unwrap();
        }
        // 端末を失くした: 連番 1 までは本人が書いたものとして残す
        alice.entries.push(KeyEntry::revoke(
            alice.user,
            alice.device.key_id(),
            BTreeMap::from([(DOC, 1)]),
            &alice.recovery,
        ));
        let result = authenticate(DOC, &read_all(temp.path()), &[alice.list()]);
        assert!(result.is_signed_by(&[0; 32], &alice.user));
        assert!(result.is_signed_by(&[1; 32], &alice.user));
        assert!(!result.is_signed_by(&[2; 32], &alice.user));
    }

    #[test]
    fn records_written_for_another_document_are_not_used() {
        let temp = TempDir::new().unwrap();
        let alice = person();
        SignatureWriter::new(&alice.device, SignedDocumentId([6; 16]), temp.path())
            .append_changes(vec![[1; 32]])
            .unwrap();
        let result = authenticate(DOC, &read_all(temp.path()), &[alice.list()]);
        assert!(result.claims.is_empty());
    }

    #[test]
    fn an_adoption_is_reported_with_who_made_it() {
        let temp = TempDir::new().unwrap();
        let alice = person();
        SignatureWriter::new(&alice.device, DOC, temp.path())
            .append_adopt(vec![[9; 32]])
            .unwrap();
        let result = authenticate(DOC, &read_all(temp.path()), &[alice.list()]);
        assert_eq!(result.adopted.len(), 1);
        assert_eq!(result.adopted[0].0, vec![[9; 32]]);
        assert_eq!(result.adopted[0].1.user, alice.user);
    }
}
