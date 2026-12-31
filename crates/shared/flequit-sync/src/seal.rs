//! 封（`sealed`）: 置き場の鍵、その配り方、荷の本体の暗号化
//!
//! - 置き場の鍵は、置き場 × 世代ごとの 256 ビットの乱数。所有者の端末が作る
//! - 受け取り鍵（X25519）あてに HPKE で包んで（[`KeyWrap`]）サーバに預ける
//! - 開けた鍵は、所有者が署名したアクセスの一覧の照合値と合うときだけ使う
//!
//! 設計: `docs/ja/develop/design/data/server-content-modes.md`「封の形」

use std::collections::BTreeMap;
use std::fmt;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use flequit_infrastructure_automerge::signatures::{ReceiveKey, SignatureRecord};
use hpke::aead::AesGcm256;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem, OpModeR, OpModeS, Serializable};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{Item, ItemBody, KeyEpoch, SpaceId, SyncError};

type Encapsulation = X25519HkdfSha256;
type EncappedKey = <Encapsulation as Kem>::EncappedKey;

/// AES-GCM のナンス（96 ビット）。乱数で決め、暗号文の前に置く
const NONCE: usize = 12;
/// HPKE の包みの前に置く、使い捨ての公開鍵の長さ
const ENCAPPED: usize = 32;

/// 用途の違う暗号文と照合値を取り違えないための、先頭の文字列
const COMMITMENT: &[u8] = b"flequit/space-key/v1\0";
const WRAP: &[u8] = b"flequit/key-wrap/v1\0";
const PREVIOUS: &[u8] = b"flequit/previous-key/v1\0";
const ITEM: &[u8] = b"flequit/sealed-item/v1\0";
const RECOVERY: &[u8] = b"flequit/recovery-receive-key/v1\0";

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the OS random number generator is unavailable");
    bytes
}

/// 受け取り鍵の秘密の方。資格情報ストアに置く
pub struct ReceiveSecret(Zeroizing<[u8; 32]>);

impl ReceiveSecret {
    pub fn generate() -> Self {
        Self(Zeroizing::new(random()))
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// 復旧用の受け取り鍵。復旧鍵の秘密から用途を分けて作るので、復旧鍵だけがあればいつでも作り直せる
    pub fn from_recovery(recovery: &[u8; 32]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(RECOVERY);
        hasher.update(recovery);
        Self(Zeroizing::new(hasher.finalize().into()))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    fn private_key(&self) -> <Encapsulation as Kem>::PrivateKey {
        <Encapsulation as Kem>::PrivateKey::from_bytes(self.0.as_slice())
            .expect("any 32 bytes are an X25519 private key")
    }

    pub fn public_key(&self) -> ReceiveKey {
        ReceiveKey(
            Encapsulation::sk_to_pk(&self.private_key())
                .to_bytes()
                .into(),
        )
    }
}

impl fmt::Debug for ReceiveSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReceiveSecret({})", self.public_key().to_hex())
    }
}

/// 1 つの受け取り鍵あてに包んだ、置き場の鍵
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct KeyWrap {
    pub recipient: ReceiveKey,
    pub wrap: Vec<u8>,
}

/// 1 つ後の世代の鍵で封じた、`epoch` の世代の鍵
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PreviousKey {
    pub epoch: u32,
    pub sealed: Vec<u8>,
}

#[derive(Clone)]
struct SpaceKey(Zeroizing<[u8; 32]>);

impl SpaceKey {
    fn generate() -> Self {
        Self(Zeroizing::new(random()))
    }

    fn encrypt(&self, context: &[u8], plain: &[u8]) -> Vec<u8> {
        let nonce: [u8; NONCE] = random();
        let mut sealed = nonce.to_vec();
        sealed.extend(
            self.cipher()
                .encrypt(
                    &Nonce::from(nonce),
                    Payload {
                        msg: plain,
                        aad: context,
                    },
                )
                .expect("the content is far below the limit of AES-GCM"),
        );
        sealed
    }

    fn decrypt(&self, context: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let (nonce, sealed) = sealed.split_first_chunk::<NONCE>()?;
        let payload = Payload {
            msg: sealed,
            aad: context,
        };
        self.cipher().decrypt(&Nonce::from(*nonce), payload).ok()
    }

    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new_from_slice(self.0.as_slice()).expect("the key has 32 bytes")
    }

    fn commitment(&self, space: SpaceId, epoch: u32) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(context(COMMITMENT, space, epoch));
        hasher.update(self.0.as_slice());
        hasher.finalize().into()
    }
}

fn context(purpose: &[u8], space: SpaceId, epoch: u32) -> Vec<u8> {
    let mut bytes = purpose.to_vec();
    bytes.extend_from_slice(space.0.as_bytes());
    bytes.extend_from_slice(&epoch.to_be_bytes());
    bytes
}

fn wrap_context(space: SpaceId, epoch: u32, recipient: &ReceiveKey) -> Vec<u8> {
    let mut bytes = context(WRAP, space, epoch);
    bytes.extend_from_slice(&recipient.0);
    bytes
}

/// 本体を結び付ける相手: 文書、記録、世代。差し替えた荷や使い回した荷は開かない
fn item_context(record: &SignatureRecord, epoch: u32) -> Vec<u8> {
    let mut bytes = ITEM.to_vec();
    bytes.extend_from_slice(&record.doc.0);
    bytes.extend_from_slice(&record.record_hash());
    bytes.extend_from_slice(&epoch.to_be_bytes());
    bytes
}

/// 1 つの置き場の、今の世代とそれより前の世代の鍵
#[derive(Clone)]
pub struct KeyRing {
    space: SpaceId,
    keys: BTreeMap<u32, SpaceKey>,
    current: u32,
}

impl fmt::Debug for KeyRing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyRing({:?}, epoch {})", self.space, self.current)
    }
}

impl KeyRing {
    /// 新しい置き場の、最初の世代の鍵を作る
    pub fn create(space: SpaceId) -> Self {
        Self::create_at(space, 1)
    }

    /// `epoch` から始まる鍵を作る。前に封をしていたことのある置き場では、使ったことの無い世代から始める
    pub fn create_at(space: SpaceId, epoch: u32) -> Self {
        Self {
            space,
            keys: BTreeMap::from([(epoch, SpaceKey::generate())]),
            current: epoch,
        }
    }

    /// 次の世代の鍵を作る。後から加わった人が過去の荷も読めるよう、今の鍵を新しい鍵で封じたものを添える
    pub fn next(&self) -> (Self, PreviousKey) {
        let epoch = self.current;
        let key = SpaceKey::generate();
        let previous = PreviousKey {
            epoch,
            sealed: key.encrypt(
                &context(PREVIOUS, self.space, epoch),
                self.current_key().0.as_slice(),
            ),
        };
        let mut next = self.clone();
        next.current = epoch.checked_add(1).expect("epochs change by hand");
        next.keys.insert(next.current, key);
        (next, previous)
    }

    /// 預けてある包みから、`secret` あてのものを開ける
    ///
    /// `epoch` は、所有者の署名を確かめたアクセスの一覧のもの。自分あての包みが無いか、開けた鍵が
    /// 照合値と合わなければ `None`。前の世代は、たどれた所までを持つ。
    pub fn open(
        space: SpaceId,
        epoch: &KeyEpoch,
        wraps: &[KeyWrap],
        previous: &[PreviousKey],
        secret: &ReceiveSecret,
    ) -> Option<Self> {
        let recipient = secret.public_key();
        let key = wraps
            .iter()
            .filter(|wrap| wrap.recipient == recipient)
            .find_map(|wrap| {
                let key = unwrap(space, epoch.epoch, wrap, secret)?;
                (key.commitment(space, epoch.epoch) == epoch.commitment).then_some(key)
            })?;
        let mut keys = BTreeMap::new();
        let mut newest = (epoch.epoch, key);
        while let Some(older) = newest.0.checked_sub(1).and_then(|older| {
            let sealed = &previous.iter().find(|key| key.epoch == older)?.sealed;
            let bytes = newest.1.decrypt(&context(PREVIOUS, space, older), sealed)?;
            Some((older, SpaceKey(Zeroizing::new(bytes.try_into().ok()?))))
        }) {
            keys.insert(newest.0, newest.1);
            newest = older;
        }
        keys.insert(newest.0, newest.1);
        Some(Self {
            space,
            keys,
            current: epoch.epoch,
        })
    }

    /// アクセスの一覧に書く、今の世代と照合値
    pub fn epoch(&self) -> KeyEpoch {
        KeyEpoch {
            epoch: self.current,
            commitment: self.current_key().commitment(self.space, self.current),
        }
    }

    /// `epoch` の世代の鍵を持っているか
    pub fn has(&self, epoch: u32) -> bool {
        self.keys.contains_key(&epoch)
    }

    /// 今の世代の鍵を `recipient` あてに包む。公開鍵として使えない値なら `None`
    pub fn wrap_for(&self, recipient: &ReceiveKey) -> Option<KeyWrap> {
        let public = <Encapsulation as Kem>::PublicKey::from_bytes(&recipient.0).ok()?;
        let (encapped, sealed) = hpke::single_shot_seal::<AesGcm256, HkdfSha256, Encapsulation>(
            &OpModeS::Base,
            &public,
            &wrap_context(self.space, self.current, recipient),
            self.current_key().0.as_slice(),
            &[],
        )
        .ok()?;
        let mut wrap = encapped.to_bytes().to_vec();
        wrap.extend(sealed);
        Some(KeyWrap {
            recipient: *recipient,
            wrap,
        })
    }

    /// 封をしていない荷に、今の世代の鍵で封をする
    pub fn seal(&self, item: Item) -> Item {
        let ItemBody::Readable(plain) = &item.body else {
            return item;
        };
        let epoch = self.current;
        let bytes = self
            .current_key()
            .encrypt(&item_context(&item.record, epoch), plain);
        Item {
            record: item.record,
            body: ItemBody::Sealed { epoch, bytes },
        }
    }

    /// 封を開ける。中身が記録と合うかは [`Item::check_readable`] で確かめる
    pub fn unseal(&self, item: Item) -> Result<Item, SyncError> {
        let ItemBody::Sealed { epoch, bytes } = &item.body else {
            return Err(SyncError::Malformed("the item is not sealed".into()));
        };
        let plain = self
            .keys
            .get(epoch)
            .and_then(|key| key.decrypt(&item_context(&item.record, *epoch), bytes))
            .ok_or_else(|| SyncError::Malformed("the seal does not open".into()))?;
        Ok(Item {
            record: item.record,
            body: ItemBody::Readable(plain),
        })
    }

    fn current_key(&self) -> &SpaceKey {
        &self.keys[&self.current]
    }
}

fn unwrap(space: SpaceId, epoch: u32, wrap: &KeyWrap, secret: &ReceiveSecret) -> Option<SpaceKey> {
    let (encapped, sealed) = wrap.wrap.split_first_chunk::<ENCAPPED>()?;
    let key = hpke::single_shot_open::<AesGcm256, HkdfSha256, Encapsulation>(
        &OpModeR::Base,
        &secret.private_key(),
        &EncappedKey::from_bytes(encapped).ok()?,
        &wrap_context(space, epoch, &wrap.recipient),
        sealed,
        &[],
    )
    .ok()?;
    let key = Zeroizing::new(key);
    Some(SpaceKey(Zeroizing::new(key.as_slice().try_into().ok()?)))
}

#[cfg(test)]
mod tests {
    use flequit_infrastructure_automerge::signatures::{RecordKind, SecretKey, SignedDocumentId};
    use uuid::Uuid;

    use super::*;

    const SPACE: SpaceId = SpaceId(Uuid::from_bytes([1; 16]));

    fn item(doc: u8) -> Item {
        Item {
            record: SignatureRecord::sign(
                &SecretKey::generate(),
                RecordKind::Changes,
                SignedDocumentId([doc; 16]),
                None,
                vec![[2; 32]],
            ),
            body: ItemBody::Readable(b"the content".to_vec()),
        }
    }

    fn wraps(ring: &KeyRing, secrets: &[&ReceiveSecret]) -> Vec<KeyWrap> {
        secrets
            .iter()
            .map(|secret| ring.wrap_for(&secret.public_key()).unwrap())
            .collect()
    }

    #[test]
    fn a_wrapped_key_opens_what_was_sealed() {
        let ring = KeyRing::create(SPACE);
        let phone = ReceiveSecret::generate();
        let wraps = wraps(&ring, &[&ReceiveSecret::generate(), &phone]);
        let plain = item(1);

        let sealed = ring.seal(plain.clone());

        let ItemBody::Sealed { epoch: 1, bytes } = &sealed.body else {
            panic!("not sealed: {sealed:?}");
        };
        assert!(!bytes.windows(7).any(|part| part == b"content"));
        let opened = KeyRing::open(SPACE, &ring.epoch(), &wraps, &[], &phone).unwrap();
        assert_eq!(opened.unseal(sealed).unwrap(), plain);
    }

    #[test]
    fn a_key_opens_only_for_its_recipient_space_and_epoch() {
        let ring = KeyRing::create(SPACE);
        let phone = ReceiveSecret::generate();
        let wraps = wraps(&ring, &[&phone]);
        let epoch = ring.epoch();
        let open = |space, epoch: &KeyEpoch, secret: &ReceiveSecret| {
            KeyRing::open(space, epoch, &wraps, &[], secret).is_some()
        };
        assert!(open(SPACE, &epoch, &phone));
        assert!(!open(SPACE, &epoch, &ReceiveSecret::generate()));
        assert!(!open(SpaceId(Uuid::from_bytes([2; 16])), &epoch, &phone));
        assert!(!open(SPACE, &KeyEpoch { epoch: 2, ..epoch }, &phone));
    }

    #[test]
    fn a_key_the_owner_did_not_sign_for_is_not_used() {
        // サーバが、自分の知っている鍵を正しく包んで配った
        let phone = ReceiveSecret::generate();
        let fake = wraps(&KeyRing::create(SPACE), &[&phone]);
        let signed = KeyRing::create(SPACE).epoch();
        assert!(KeyRing::open(SPACE, &signed, &fake, &[], &phone).is_none());
    }

    #[test]
    fn a_body_cannot_be_moved_to_another_record_or_epoch() {
        let ring = KeyRing::create(SPACE);
        let sealed = ring.seal(item(1));
        let moved = Item {
            record: item(1).record,
            body: sealed.body.clone(),
        };
        assert!(ring.unseal(moved).is_err());

        let (next, _) = ring.next();
        let ItemBody::Sealed { bytes, .. } = sealed.body.clone() else {
            unreachable!()
        };
        let relabelled = Item {
            record: sealed.record,
            body: ItemBody::Sealed { epoch: 2, bytes },
        };
        assert!(next.unseal(relabelled).is_err());
        assert!(ring.unseal(item(1)).is_err());
    }

    #[test]
    fn the_newest_key_opens_every_earlier_epoch() {
        let first = KeyRing::create(SPACE);
        let (second, from_first) = first.next();
        let (third, from_second) = second.next();
        let old = first.seal(item(1));
        let newcomer = ReceiveSecret::generate();
        let wraps = wraps(&third, &[&newcomer]);

        let open = |previous: &[PreviousKey]| {
            KeyRing::open(SPACE, &third.epoch(), &wraps, previous, &newcomer).unwrap()
        };
        let ring = open(&[from_first.clone(), from_second.clone()]);
        assert!(ring.unseal(old.clone()).is_ok());
        assert_eq!(ring.epoch(), third.epoch());
        // 途中が欠けていれば、開ける所まで
        let ring = open(&[from_first]);
        assert!(ring.unseal(old).is_err());
        assert!(ring.unseal(third.seal(item(1))).is_ok());
        // 外した人が持つ前の鍵では、後の荷を開けない
        assert!(second.unseal(third.seal(item(1))).is_err());
    }

    #[test]
    fn the_recovery_receive_key_is_made_again_from_the_recovery_key() {
        let recovery = SecretKey::generate().to_bytes();
        let secret = ReceiveSecret::from_recovery(&recovery);
        assert_eq!(
            secret.public_key(),
            ReceiveSecret::from_recovery(&recovery).public_key()
        );
        assert_ne!(secret.as_bytes(), &recovery);
    }

    #[test]
    fn secrets_are_not_printed() {
        let secret = ReceiveSecret::generate();
        assert!(!format!("{secret:?}").contains(&hex::encode(secret.as_bytes())));
    }
}
