//! 鍵（Ed25519）と鍵 ID

use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

use super::SignatureError;

/// 鍵 ID: 公開鍵（32 バイト）の SHA-256
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyId(pub [u8; 32]);

impl KeyId {
    /// 記録のファイル名や JSON に使う 16 進（小文字、64 文字）
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(value: &str) -> Result<Self, SignatureError> {
        Ok(Self(decode_fixed(value, "key id")?))
    }

    /// 人が見比べるための指紋。先頭 10 バイトを 4 文字ずつ区切った 16 進
    pub fn fingerprint(&self) -> String {
        hex::encode(&self.0[..10])
            .as_bytes()
            .chunks(4)
            .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
            .collect::<Vec<_>>()
            .join("-")
    }
}

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyId({})", self.fingerprint())
    }
}

/// 公開鍵
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PublicKey(VerifyingKey);

impl PublicKey {
    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self, SignatureError> {
        VerifyingKey::from_bytes(bytes)
            .map(Self)
            .map_err(|e| SignatureError::Malformed(format!("public key: {e}")))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }

    pub fn key_id(&self) -> KeyId {
        KeyId(Sha256::digest(self.as_bytes()).into())
    }

    /// `message` への署名が正しいか。弱い鍵や改変を受け付けない厳しい検証を使う
    pub fn verify(&self, message: &[u8], signature: &[u8; 64]) -> bool {
        let signature = Signature::from_bytes(signature);
        self.0.verify_strict(message, &signature).is_ok()
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", self.key_id().fingerprint())
    }
}

/// 端末を承認するときに 2 台の画面で見比べる確認コード（6 桁 × 2 組）
///
/// ②の起点（指紋）と新しい端末の公開鍵から作るので、どちらかが別物なら一致しない。
pub fn confirmation_code(root: &KeyId, public_key: &PublicKey) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"flequit/confirmation/v1\0");
    hasher.update(root.0);
    hasher.update(public_key.as_bytes());
    let digest = hasher.finalize();
    let mut value = [0u8; 8];
    value.copy_from_slice(&digest[..8]);
    let number = u64::from_be_bytes(value) % 1_000_000_000_000;
    format!("{:06} {:06}", number / 1_000_000, number % 1_000_000)
}

/// 秘密鍵。中身は表示しない。手放すとメモリから消える（`ed25519-dalek` の zeroize）
pub struct SecretKey(SigningKey);

impl SecretKey {
    /// OS の乱数から新しい鍵を作る
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).expect("the OS random number generator is unavailable");
        let key = Self(SigningKey::from_bytes(&seed));
        seed.fill(0);
        key
    }

    /// 保存しておいた 32 バイトから戻す
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self(SigningKey::from_bytes(bytes))
    }

    /// 資格情報ストアへ保存する 32 バイト
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0.to_bytes()
    }

    pub fn public_key(&self) -> PublicKey {
        PublicKey(self.0.verifying_key())
    }

    pub fn key_id(&self) -> KeyId {
        self.public_key().key_id()
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.0.sign(message).to_bytes()
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretKey({})", self.key_id().fingerprint())
    }
}

/// 16 進の文字列を決まった長さのバイト列に戻す
pub(super) fn decode_fixed<const N: usize>(
    value: &str,
    what: &str,
) -> Result<[u8; N], SignatureError> {
    let bytes =
        hex::decode(value).map_err(|e| SignatureError::Malformed(format!("{what}: {e}")))?;
    bytes
        .try_into()
        .map_err(|_| SignatureError::Malformed(format!("{what}: expected {N} bytes")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_verifies_only_for_its_message_and_key() {
        let key = SecretKey::generate();
        let other = SecretKey::generate();
        let signature = key.sign(b"hello");
        assert!(key.public_key().verify(b"hello", &signature));
        assert!(!key.public_key().verify(b"hellO", &signature));
        assert!(!other.public_key().verify(b"hello", &signature));
    }

    #[test]
    fn a_secret_key_round_trips_through_its_bytes() {
        let key = SecretKey::generate();
        let restored = SecretKey::from_bytes(&key.to_bytes());
        assert_eq!(restored.key_id(), key.key_id());
    }

    #[test]
    fn a_key_id_round_trips_through_hex_and_has_a_short_fingerprint() {
        let id = SecretKey::generate().key_id();
        assert_eq!(KeyId::from_hex(&id.to_hex()).unwrap(), id);
        assert_eq!(id.to_hex().len(), 64);
        assert_eq!(id.fingerprint().len(), 24);
        assert!(KeyId::from_hex("abcd").is_err());
    }

    #[test]
    fn secrets_are_not_printed() {
        let key = SecretKey::generate();
        let printed = format!("{key:?}");
        assert!(!printed.contains(&hex::encode(key.to_bytes())));
    }
}
