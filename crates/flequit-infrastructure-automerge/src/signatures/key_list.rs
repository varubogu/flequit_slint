//! 鍵の一覧の項目（追加・失効・受け取り鍵）と、その評価
//!
//! 項目はそれぞれ自分の署名を持つので、どの文書のどの変更で届いたかに関わらず確かめられる。
//! ②の鍵の連鎖の起点は復旧鍵（その鍵 ID が②の指紋）で、復旧鍵が自分自身を追加する項目から始まる。

use std::collections::{BTreeMap, HashMap};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_model::types::id_types::UserId;
use serde::{Deserialize, Serialize};

use super::SignatureError;
use super::keys::{KeyId, PublicKey, SecretKey, decode_fixed};
use super::record::SignedDocumentId;

const DOMAIN: &[u8] = b"flequit/key-entry/v1\0";
const VERSION: u32 = 1;

/// 鍵の役割
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyRole {
    /// 端末鍵。変更に署名する
    Device,
    /// Web のためにサーバへ委ねた鍵。変更に署名するだけで、鍵の一覧は変えられない
    Server,
    /// 復旧鍵。②の起点。新しい端末鍵の承認にだけ使う
    Recovery,
}

impl KeyRole {
    fn byte(self) -> u8 {
        match self {
            Self::Device => 0x01,
            Self::Server => 0x02,
            Self::Recovery => 0x03,
        }
    }
}

/// 項目の中身
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum KeyEntryOp {
    Add {
        role: KeyRole,
        public_key: PublicKey,
    },
    /// `cutoff`: 文書ごとに「この連番までの記録を有効とする」。書いていない文書の記録はすべて無効
    Revoke {
        key: KeyId,
        cutoff: BTreeMap<SignedDocumentId, u64>,
    },
    /// 承認した鍵（端末鍵か復旧鍵）の持ち主が、置き場の鍵を受け取る公開鍵
    Receive { public_key: ReceiveKey },
}

/// 受け取り鍵の公開鍵（X25519）。`sealed` のサーバで、置き場の鍵をこの鍵あてに包む
///
/// 使い方は `flequit-sync` が決める。ここでは署名で持ち主を確かめる値としてだけ扱う。
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ReceiveKey(pub [u8; 32]);

impl ReceiveKey {
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(value: &str) -> Result<Self, SignatureError> {
        Ok(Self(decode_fixed(value, "receive key")?))
    }
}

/// 鍵の一覧の項目 1 件
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct KeyEntry {
    pub user: UserId,
    pub op: KeyEntryOp,
    /// 承認した鍵
    pub by: KeyId,
    pub sig: [u8; 64],
}

impl KeyEntry {
    /// 鍵を追加する項目。`approver` は同じ②の有効な端末鍵か復旧鍵
    pub fn add(user: UserId, role: KeyRole, public_key: PublicKey, approver: &SecretKey) -> Self {
        Self::signed(user, KeyEntryOp::Add { role, public_key }, approver)
    }

    /// ②を作るときの起点: 復旧鍵が自分自身を追加する
    pub fn root(user: UserId, recovery: &SecretKey) -> Self {
        Self::add(user, KeyRole::Recovery, recovery.public_key(), recovery)
    }

    /// 鍵を失効させる項目
    pub fn revoke(
        user: UserId,
        key: KeyId,
        cutoff: BTreeMap<SignedDocumentId, u64>,
        approver: &SecretKey,
    ) -> Self {
        Self::signed(user, KeyEntryOp::Revoke { key, cutoff }, approver)
    }

    /// `owner`（端末鍵か復旧鍵）の受け取り鍵を公開する項目
    pub fn receive(user: UserId, public_key: ReceiveKey, owner: &SecretKey) -> Self {
        Self::signed(user, KeyEntryOp::Receive { public_key }, owner)
    }

    fn signed(user: UserId, op: KeyEntryOp, approver: &SecretKey) -> Self {
        let mut entry = Self {
            user,
            op,
            by: approver.key_id(),
            sig: [0; 64],
        };
        entry.sig = approver.sign(&entry.signed_bytes());
        entry
    }

    /// 署名するバイト列（`change-signatures.md`「鍵の一覧の項目」）
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(DOMAIN);
        match &self.op {
            KeyEntryOp::Add { role, public_key } => {
                bytes.push(0x01);
                bytes.extend_from_slice(self.user.0.as_bytes());
                bytes.push(role.byte());
                bytes.extend_from_slice(public_key.as_bytes());
            }
            KeyEntryOp::Revoke { key, cutoff } => {
                bytes.push(0x02);
                bytes.extend_from_slice(self.user.0.as_bytes());
                bytes.extend_from_slice(&key.0);
                bytes.extend_from_slice(&(cutoff.len() as u32).to_be_bytes());
                // BTreeMap なので文書 ID の順に並ぶ
                for (doc, seq) in cutoff {
                    bytes.extend_from_slice(&doc.0);
                    bytes.extend_from_slice(&seq.to_be_bytes());
                }
            }
            KeyEntryOp::Receive { public_key } => {
                bytes.push(0x03);
                bytes.extend_from_slice(self.user.0.as_bytes());
                bytes.extend_from_slice(&public_key.0);
            }
        }
        bytes.extend_from_slice(&self.by.0);
        bytes
    }

    /// `approver` が承認した項目として署名が正しいか（鍵 ID の一致も確かめる）
    pub fn verify(&self, approver: &PublicKey) -> bool {
        approver.key_id() == self.by && approver.verify(&self.signed_bytes(), &self.sig)
    }

    pub fn to_json(&self) -> String {
        let wire = match &self.op {
            KeyEntryOp::Add { role, public_key } => Wire::Add {
                v: VERSION,
                role: *role,
                user: self.user.to_string(),
                public_key: hex::encode(public_key.as_bytes()),
                by: self.by.to_hex(),
                sig: URL_SAFE_NO_PAD.encode(self.sig),
            },
            KeyEntryOp::Revoke { key, cutoff } => Wire::Revoke {
                v: VERSION,
                user: self.user.to_string(),
                key: key.to_hex(),
                cutoff: cutoff
                    .iter()
                    .map(|(doc, seq)| (doc.to_hex(), *seq))
                    .collect(),
                by: self.by.to_hex(),
                sig: URL_SAFE_NO_PAD.encode(self.sig),
            },
            KeyEntryOp::Receive { public_key } => Wire::Receive {
                v: VERSION,
                user: self.user.to_string(),
                public_key: public_key.to_hex(),
                by: self.by.to_hex(),
                sig: URL_SAFE_NO_PAD.encode(self.sig),
            },
        };
        serde_json::to_string(&wire).expect("a key entry always serializes")
    }

    pub fn from_json(text: &str) -> Result<Self, SignatureError> {
        let wire: Wire =
            serde_json::from_str(text).map_err(|e| SignatureError::Malformed(e.to_string()))?;
        let (v, user, by, sig, op) = match wire {
            Wire::Add {
                v,
                role,
                user,
                public_key,
                by,
                sig,
            } => {
                let public_key = PublicKey::from_bytes(&decode_fixed(&public_key, "public key")?)?;
                (v, user, by, sig, KeyEntryOp::Add { role, public_key })
            }
            Wire::Revoke {
                v,
                user,
                key,
                cutoff,
                by,
                sig,
            } => {
                let cutoff = cutoff
                    .iter()
                    .map(|(doc, seq)| Ok((SignedDocumentId::from_hex(doc)?, *seq)))
                    .collect::<Result<_, SignatureError>>()?;
                (
                    v,
                    user,
                    by,
                    sig,
                    KeyEntryOp::Revoke {
                        key: KeyId::from_hex(&key)?,
                        cutoff,
                    },
                )
            }
            Wire::Receive {
                v,
                user,
                public_key,
                by,
                sig,
            } => {
                let public_key = ReceiveKey::from_hex(&public_key)?;
                (v, user, by, sig, KeyEntryOp::Receive { public_key })
            }
        };
        if v != VERSION {
            return Err(SignatureError::Malformed(format!(
                "unsupported key entry version {v}"
            )));
        }
        Ok(Self {
            user: UserId::try_from_str(&user)
                .map_err(|e| SignatureError::Malformed(format!("user: {e}")))?,
            op,
            by: KeyId::from_hex(&by)?,
            sig: URL_SAFE_NO_PAD
                .decode(&sig)
                .map_err(|e| SignatureError::Malformed(format!("sig: {e}")))?
                .try_into()
                .map_err(|_| SignatureError::Malformed("sig: expected 64 bytes".into()))?,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Wire {
    Add {
        v: u32,
        role: KeyRole,
        user: String,
        public_key: String,
        by: String,
        sig: String,
    },
    Revoke {
        v: u32,
        user: String,
        key: String,
        cutoff: BTreeMap<String, u64>,
        by: String,
        sig: String,
    },
    Receive {
        v: u32,
        user: String,
        public_key: String,
        by: String,
        sig: String,
    },
}

/// 評価した後の、有効な鍵 1 つ
#[derive(Clone, Debug)]
pub struct ValidKey {
    pub public_key: PublicKey,
    pub role: KeyRole,
    /// 失効していれば、文書ごとの有効な連番の上限
    pub cutoff: Option<BTreeMap<SignedDocumentId, u64>>,
}

/// ある②の鍵の一覧を評価したもの
#[derive(Clone, Debug)]
pub struct KeyList {
    pub user: UserId,
    pub root: KeyId,
    keys: HashMap<KeyId, ValidKey>,
    /// 受け取り鍵と、それを公開した鍵
    receive_keys: BTreeMap<ReceiveKey, KeyId>,
}

impl KeyList {
    /// `root`（②の指紋＝復旧鍵の鍵 ID）を起点に、`entries` から有効な鍵を決める
    ///
    /// - 起点は、復旧鍵が自分自身を追加する項目があるときだけ有効。無ければ鍵は 1 つも無い
    /// - どの項目も、署名できるのは同じ②の有効な端末鍵か起点だけ。サーバへ委ねた鍵の署名は認めない。
    ///   認めると、委ねるのをやめた後も、その鍵で足した端末が残る
    /// - 追加は、承認の連鎖を、増えなくなるまでたどる
    /// - 復旧鍵として認めるのは起点だけ。ほかの `Recovery` の追加は無視する
    /// - 起点は失効させられない。同じ鍵の失効が複数あれば、
    ///   文書ごとに小さい方の連番を取り、どれかに書かれていない文書は無効とする
    /// - 失効した鍵がそれ以前に承認した鍵は有効なまま（項目の間に順序が無いため。止めたい鍵は個別に失効させる）
    /// - 受け取り鍵は、公開した鍵の持ち主のもの
    /// - 別の②の項目と、署名の正しくない項目は使わない
    pub fn evaluate(user: UserId, root: KeyId, entries: &[KeyEntry]) -> Self {
        let mine: Vec<&KeyEntry> = entries.iter().filter(|entry| entry.user == user).collect();
        let mut keys: HashMap<KeyId, ValidKey> = HashMap::new();

        let root_entry = mine.iter().find_map(|entry| match &entry.op {
            KeyEntryOp::Add {
                role: KeyRole::Recovery,
                public_key,
            } if public_key.key_id() == root && entry.by == root && entry.verify(public_key) => {
                Some(*public_key)
            }
            _ => None,
        });
        let Some(root_public) = root_entry else {
            return Self {
                user,
                root,
                keys,
                receive_keys: BTreeMap::new(),
            };
        };
        keys.insert(
            root,
            ValidKey {
                public_key: root_public,
                role: KeyRole::Recovery,
                cutoff: None,
            },
        );

        loop {
            let mut grew = false;
            for entry in &mine {
                let KeyEntryOp::Add { role, public_key } = &entry.op else {
                    continue;
                };
                let id = public_key.key_id();
                if *role == KeyRole::Recovery || keys.contains_key(&id) {
                    continue;
                }
                if is_approved(&keys, entry) {
                    keys.insert(
                        id,
                        ValidKey {
                            public_key: *public_key,
                            role: *role,
                            cutoff: None,
                        },
                    );
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }

        let mut cutoffs: HashMap<KeyId, Vec<&BTreeMap<SignedDocumentId, u64>>> = HashMap::new();
        for entry in &mine {
            let KeyEntryOp::Revoke { key, cutoff } = &entry.op else {
                continue;
            };
            if *key == root || !keys.contains_key(key) {
                continue;
            }
            if is_approved(&keys, entry) {
                cutoffs.entry(*key).or_default().push(cutoff);
            }
        }
        for (key, revocations) in cutoffs {
            let docs = revocations[0]
                .keys()
                .filter(|doc| revocations.iter().all(|cutoff| cutoff.contains_key(doc)));
            let merged = docs
                .map(|doc| {
                    let seq = revocations
                        .iter()
                        .map(|cutoff| cutoff[doc])
                        .min()
                        .unwrap_or(0);
                    (*doc, seq)
                })
                .collect();
            if let Some(valid) = keys.get_mut(&key) {
                valid.cutoff = Some(merged);
            }
        }

        let mut receive_keys = BTreeMap::new();
        for entry in &mine {
            if let KeyEntryOp::Receive { public_key } = &entry.op
                && is_approved(&keys, entry)
            {
                receive_keys.insert(*public_key, entry.by);
            }
        }

        Self {
            user,
            root,
            keys,
            receive_keys,
        }
    }

    /// この一覧の中で `entry` が効いているか。効かない項目は、預かっても届けても意味がない
    pub fn is_in_effect(&self, entry: &KeyEntry) -> bool {
        let has_target = match &entry.op {
            KeyEntryOp::Add { public_key, role } => self
                .key(&public_key.key_id())
                .is_some_and(|key| key.role == *role),
            KeyEntryOp::Revoke { key, .. } => *key != self.root && self.key(key).is_some(),
            KeyEntryOp::Receive { .. } => true,
        };
        has_target && entry.user == self.user && is_approved(&self.keys, entry)
    }

    /// 置き場の鍵を包んで渡してよい受け取り鍵: 失効していない端末のものと、復旧用のもの
    pub fn receive_keys(&self) -> impl Iterator<Item = ReceiveKey> {
        self.receive_keys
            .iter()
            .filter(|(_, owner)| self.keys[owner].cutoff.is_none())
            .map(|(key, _)| *key)
    }

    /// `key` が一覧に受け取り鍵を公開しているか
    pub fn has_receive_key_of(&self, key: &KeyId) -> bool {
        self.receive_keys.values().any(|owner| owner == key)
    }

    pub fn key(&self, key: &KeyId) -> Option<&ValidKey> {
        self.keys.get(key)
    }

    /// 有効な鍵すべて（失効したものも、境目付きで含む）
    pub fn keys(&self) -> impl Iterator<Item = (&KeyId, &ValidKey)> {
        self.keys.iter()
    }

    /// `key` が文書 `doc` の連番 `seq` の記録に署名してよいか（復旧鍵は変更に署名しない）
    pub fn allows(&self, key: &KeyId, doc: SignedDocumentId, seq: u64) -> bool {
        let Some(valid) = self.keys.get(key) else {
            return false;
        };
        if valid.role == KeyRole::Recovery {
            return false;
        }
        match &valid.cutoff {
            None => true,
            Some(cutoff) => cutoff.get(&doc).is_some_and(|last| seq <= *last),
        }
    }
}

/// 鍵の一覧を変えてよい鍵（端末鍵か起点）が、`entry` に正しく署名しているか
fn is_approved(keys: &HashMap<KeyId, ValidKey>, entry: &KeyEntry) -> bool {
    keys.get(&entry.by).is_some_and(|approver| {
        approver.role != KeyRole::Server && entry.verify(&approver.public_key)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: SignedDocumentId = SignedDocumentId([1; 16]);
    const OTHER_DOC: SignedDocumentId = SignedDocumentId([2; 16]);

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

    #[test]
    fn a_device_approved_by_the_recovery_key_signs_and_the_recovery_key_does_not() {
        let me = person();
        let list = me.list();
        assert!(list.allows(&me.device.key_id(), DOC, 100));
        assert!(!list.allows(&me.recovery.key_id(), DOC, 0));
    }

    #[test]
    fn a_second_device_approved_by_the_first_is_valid() {
        let mut me = person();
        let second = SecretKey::generate();
        me.entries.push(KeyEntry::add(
            me.user,
            KeyRole::Device,
            second.public_key(),
            &me.device,
        ));
        assert!(me.list().allows(&second.key_id(), DOC, 0));
    }

    #[test]
    fn without_the_root_entry_no_key_is_valid() {
        let mut me = person();
        me.entries.remove(0);
        assert!(!me.list().allows(&me.device.key_id(), DOC, 0));
    }

    #[test]
    fn an_add_approved_by_a_stranger_or_for_another_user_is_ignored() {
        let mut me = person();
        let stranger = SecretKey::generate();
        let sneaky = SecretKey::generate();
        me.entries.push(KeyEntry::add(
            me.user,
            KeyRole::Device,
            sneaky.public_key(),
            &stranger,
        ));
        let other = person();
        me.entries.push(KeyEntry::add(
            other.user,
            KeyRole::Device,
            sneaky.public_key(),
            &me.device,
        ));
        assert!(!me.list().allows(&sneaky.key_id(), DOC, 0));
    }

    #[test]
    fn a_key_entrusted_to_a_server_signs_changes_but_cannot_change_the_key_list() {
        let mut me = person();
        let web = SecretKey::generate();
        let sneaked_in = SecretKey::generate();
        let next = SecretKey::generate();
        me.entries.push(KeyEntry::add(
            me.user,
            KeyRole::Server,
            web.public_key(),
            &me.device,
        ));
        let by_web = [
            KeyEntry::add(me.user, KeyRole::Device, sneaked_in.public_key(), &web),
            KeyEntry::add(me.user, KeyRole::Server, sneaked_in.public_key(), &web),
            KeyEntry::revoke(me.user, me.device.key_id(), BTreeMap::new(), &web),
            KeyEntry::receive(me.user, ReceiveKey([1; 32]), &web),
        ];
        // 認められない鍵の先の承認も続かない
        let by_sneaked_in = KeyEntry::add(me.user, KeyRole::Device, next.public_key(), &sneaked_in);
        let honest = me.entries.clone();

        // 項目の順序によらない
        me.entries.splice(0..0, by_web.clone());
        me.entries.push(by_sneaked_in.clone());
        for _ in 0..2 {
            let list = me.list();
            assert!(list.allows(&web.key_id(), DOC, 0));
            assert!(list.allows(&me.device.key_id(), DOC, 0));
            assert!(list.key(&sneaked_in.key_id()).is_none());
            assert!(list.key(&next.key_id()).is_none());
            assert_eq!(list.receive_keys().count(), 0);
            assert!(honest.iter().all(|entry| list.is_in_effect(entry)));
            assert!(!by_web.iter().any(|entry| list.is_in_effect(entry)));
            assert!(!list.is_in_effect(&by_sneaked_in));
            me.entries.reverse();
        }

        // 端末が委ねるのをやめれば、何も残らない
        let stop = KeyEntry::revoke(me.user, web.key_id(), BTreeMap::new(), &me.device);
        me.entries.push(stop);
        let list = me.list();
        assert!(!list.allows(&web.key_id(), DOC, 0));
        assert!(!list.allows(&sneaked_in.key_id(), DOC, 0));
        // 同じ鍵を端末が承認しても、委ねた鍵の署名した項目は効かないまま
        let approval = KeyEntry::add(
            me.user,
            KeyRole::Device,
            sneaked_in.public_key(),
            &me.device,
        );
        me.entries.push(approval.clone());
        let list = me.list();
        assert!(list.is_in_effect(&approval));
        assert!(!by_web.iter().any(|entry| list.is_in_effect(entry)));
    }

    #[test]
    fn a_forged_signature_is_ignored() {
        let mut me = person();
        let sneaky = SecretKey::generate();
        let mut forged = KeyEntry::add(me.user, KeyRole::Device, sneaky.public_key(), &sneaky);
        forged.by = me.device.key_id();
        me.entries.push(forged);
        assert!(!me.list().allows(&sneaky.key_id(), DOC, 0));
    }

    #[test]
    fn a_revoked_key_is_valid_only_up_to_its_cutoff_and_only_in_listed_documents() {
        let mut me = person();
        let cutoff = BTreeMap::from([(DOC, 4)]);
        me.entries.push(KeyEntry::revoke(
            me.user,
            me.device.key_id(),
            cutoff,
            &me.recovery,
        ));
        let list = me.list();
        assert!(list.allows(&me.device.key_id(), DOC, 4));
        assert!(!list.allows(&me.device.key_id(), DOC, 5));
        assert!(!list.allows(&me.device.key_id(), OTHER_DOC, 0));
    }

    #[test]
    fn two_revocations_keep_the_stricter_cutoff() {
        let mut me = person();
        let second = SecretKey::generate();
        me.entries.push(KeyEntry::add(
            me.user,
            KeyRole::Device,
            second.public_key(),
            &me.recovery,
        ));
        let target = me.device.key_id();
        me.entries.push(KeyEntry::revoke(
            me.user,
            target,
            BTreeMap::from([(DOC, 9), (OTHER_DOC, 3)]),
            &me.recovery,
        ));
        me.entries.push(KeyEntry::revoke(
            me.user,
            target,
            BTreeMap::from([(DOC, 6)]),
            &second,
        ));
        let list = me.list();
        assert!(list.allows(&target, DOC, 6));
        assert!(!list.allows(&target, DOC, 7));
        assert!(
            !list.allows(&target, OTHER_DOC, 0),
            "a document missing from one revocation is cut"
        );
    }

    #[test]
    fn the_root_cannot_be_revoked_and_a_second_recovery_key_is_ignored() {
        let mut me = person();
        me.entries.push(KeyEntry::revoke(
            me.user,
            me.recovery.key_id(),
            BTreeMap::new(),
            &me.device,
        ));
        let rogue = SecretKey::generate();
        me.entries.push(KeyEntry::add(
            me.user,
            KeyRole::Recovery,
            rogue.public_key(),
            &me.device,
        ));
        let list = me.list();
        assert!(
            list.key(&me.recovery.key_id())
                .is_some_and(|key| key.cutoff.is_none())
        );
        assert!(list.key(&rogue.key_id()).is_none());
    }

    #[test]
    fn entries_round_trip_through_json() {
        let me = person();
        let revoke = KeyEntry::revoke(
            me.user,
            me.device.key_id(),
            BTreeMap::from([(DOC, 2)]),
            &me.recovery,
        );
        for entry in me.entries.iter().chain([&revoke]) {
            let parsed = KeyEntry::from_json(&entry.to_json()).unwrap();
            assert_eq!(&parsed, entry);
        }
        let mut parsed = me.entries.clone();
        parsed.push(KeyEntry::from_json(&revoke.to_json()).unwrap());
        assert!(
            !KeyList::evaluate(me.user, me.recovery.key_id(), &parsed).allows(
                &me.device.key_id(),
                DOC,
                3
            )
        );
    }

    #[test]
    fn receive_keys_come_from_devices_that_are_still_valid() {
        let user = UserId::new();
        let (recovery, phone, laptop, web, stranger) = (
            SecretKey::generate(),
            SecretKey::generate(),
            SecretKey::generate(),
            SecretKey::generate(),
            SecretKey::generate(),
        );
        let receive =
            |byte: u8, owner: &SecretKey| KeyEntry::receive(user, ReceiveKey([byte; 32]), owner);
        let mut entries = vec![
            KeyEntry::root(user, &recovery),
            KeyEntry::add(user, KeyRole::Device, phone.public_key(), &recovery),
            KeyEntry::add(user, KeyRole::Device, laptop.public_key(), &phone),
            KeyEntry::add(user, KeyRole::Server, web.public_key(), &phone),
            receive(1, &recovery),
            receive(2, &phone),
            receive(3, &laptop),
            // サーバへ委ねた鍵と、一覧に無い鍵は受け取れない
            receive(4, &web),
            receive(5, &stranger),
        ];
        for entry in &entries {
            assert_eq!(KeyEntry::from_json(&entry.to_json()).unwrap(), *entry);
        }
        // 署名した後で公開鍵をすり替えたもの
        let mut forged = receive(6, &phone);
        forged.op = KeyEntryOp::Receive {
            public_key: ReceiveKey([7; 32]),
        };
        entries.push(forged);

        let valid = |entries: &[KeyEntry]| -> Vec<u8> {
            KeyList::evaluate(user, recovery.key_id(), entries)
                .receive_keys()
                .map(|key| key.0[0])
                .collect()
        };
        assert_eq!(valid(&entries), [1, 2, 3]);

        entries.push(KeyEntry::revoke(
            user,
            laptop.key_id(),
            BTreeMap::new(),
            &phone,
        ));
        assert_eq!(valid(&entries), [1, 2]);
    }
}
