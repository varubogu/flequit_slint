//! 保存時の暗号化

use std::fmt;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};

use super::StoreError;
use crate::secret::random_bytes;

const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

/// 暗号化で増えるバイト数
pub(super) const OVERHEAD: usize = NONCE_LEN + TAG_LEN;

/// 保存時の鍵（AES-256-GCM）。データベースとは別に保管する
#[derive(Clone)]
pub struct StorageKey(Aes256Gcm);

impl StorageKey {
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self(Aes256Gcm::new(bytes.into()))
    }

    /// 暗号化したものの前に、毎回新しく作る 12 バイトの値を付けて返す。
    /// `context` は置き場所を表し、同じものを渡さないと復号できない（別の行への差し替えを見つける）
    pub(super) fn encrypt(&self, context: &[u8], plain: &[u8]) -> Result<Vec<u8>, StoreError> {
        let nonce: [u8; NONCE_LEN] = random_bytes();
        let sealed = self
            .0
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: plain,
                    aad: context,
                },
            )
            .map_err(|_| StoreError::Invalid("the data is too large to encrypt".into()))?;
        let mut bytes = nonce.to_vec();
        bytes.extend_from_slice(&sealed);
        Ok(bytes)
    }

    pub(super) fn decrypt(&self, context: &[u8], bytes: &[u8]) -> Result<Vec<u8>, StoreError> {
        let corrupt = || StoreError::Corrupt("a stored value cannot be decrypted".into());
        let (nonce, sealed) = bytes.split_first_chunk::<NONCE_LEN>().ok_or_else(corrupt)?;
        self.0
            .decrypt(
                &Nonce::from(*nonce),
                Payload {
                    msg: sealed,
                    aad: context,
                },
            )
            .map_err(|_| corrupt())
    }
}

impl fmt::Debug for StorageKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StorageKey(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_opens_only_with_its_key_in_its_place() {
        let key = StorageKey::from_bytes(&[1; 32]);
        let bytes = key.encrypt(b"row 1", b"secret").unwrap();
        assert_eq!(bytes.len(), b"secret".len() + OVERHEAD);
        assert_eq!(key.decrypt(b"row 1", &bytes).unwrap(), b"secret");
        assert!(key.decrypt(b"row 2", &bytes).is_err());
        assert!(
            StorageKey::from_bytes(&[2; 32])
                .decrypt(b"row 1", &bytes)
                .is_err()
        );
        let mut changed = bytes.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(key.decrypt(b"row 1", &changed).is_err());
        assert!(key.decrypt(b"row 1", &bytes[..5]).is_err());
        assert_ne!(key.encrypt(b"row 1", b"secret").unwrap(), bytes);
    }
}
