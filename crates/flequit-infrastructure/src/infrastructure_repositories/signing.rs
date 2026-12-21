//! [`SigningPort`] の実装: 鍵の生成、復旧鍵の文字列、端末鍵の有効化
//!
//! 設計: `docs/ja/develop/design/data/change-signatures.md`

use flequit_core::ports::signing::{
    NewSigningIdentity, SecretStore, SigningPort, device_key_secret_name,
};
use flequit_infrastructure_automerge::signatures::{
    KeyEntry, KeyId, KeyRole, SecretKey, SigningState,
};
use flequit_model::types::id_types::{DeviceId, UserId};
use flequit_types::errors::repository_error::RepositoryError;

use super::InfrastructureRepositories;

/// 鍵の生成と項目の署名（どの実装でも同じ）
fn create_identity<S: SecretStore>(
    user_id: &UserId,
    device_id: &DeviceId,
    store: &S,
) -> Result<NewSigningIdentity, RepositoryError> {
    let recovery = SecretKey::generate();
    let device = SecretKey::generate();
    let root = recovery.key_id();
    let entries = vec![
        KeyEntry::root(*user_id, &recovery).to_json(),
        KeyEntry::add(*user_id, KeyRole::Device, device.public_key(), &recovery).to_json(),
    ];
    store
        .write_secret(&device_key_secret_name(device_id), &device.to_bytes())
        .map_err(|error| {
            RepositoryError::IOError(format!("could not store the device key: {error}"))
        })?;
    Ok(NewSigningIdentity {
        root: root.to_hex(),
        entries,
        fingerprint: root.fingerprint(),
        recovery_code: recovery_code(&recovery.to_bytes()),
    })
}

/// `store` の端末鍵を読み、`signing` を有効にする
fn activate<S: SecretStore>(
    signing: Option<&SigningState>,
    device_id: &DeviceId,
    store: &S,
) -> Result<bool, RepositoryError> {
    let Some(signing) = signing else {
        return Ok(false);
    };
    let secret = store
        .read_secret(&device_key_secret_name(device_id))
        .map_err(|error| {
            RepositoryError::IOError(format!("could not read the device key: {error}"))
        })?;
    let Some(secret) = secret else {
        return Ok(false);
    };
    let bytes: [u8; 32] = secret.try_into().map_err(|_| {
        RepositoryError::ConversionError("the stored device key is malformed".into())
    })?;
    signing.activate(SecretKey::from_bytes(&bytes));
    Ok(true)
}

fn fingerprint(root: &str) -> Option<String> {
    KeyId::from_hex(root).ok().map(|id| id.fingerprint())
}

/// 復旧鍵を人が書き留められる形にする: RFC 4648 の base32（パディング無し）を 4 文字ずつ区切る
pub fn recovery_code(secret: &[u8; 32]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for byte in secret {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    out.as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

impl SigningPort for InfrastructureRepositories {
    fn create_signing_identity<S: SecretStore>(
        &self,
        user_id: &UserId,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<NewSigningIdentity, RepositoryError> {
        create_identity(user_id, device_id, store)
    }

    fn activate_device_key<S: SecretStore>(
        &self,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<bool, RepositoryError> {
        let signing = self
            .unified_manager
            .automerge_sync()
            .map(|processor| processor.targets().signing());
        activate(signing, device_id, store)
    }

    fn fingerprint(&self, root: &str) -> Option<String> {
        fingerprint(root)
    }
}

#[cfg(test)]
impl SigningPort for super::mock::MockInfrastructureRepositories {
    fn create_signing_identity<S: SecretStore>(
        &self,
        user_id: &UserId,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<NewSigningIdentity, RepositoryError> {
        create_identity(user_id, device_id, store)
    }

    fn activate_device_key<S: SecretStore>(
        &self,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<bool, RepositoryError> {
        activate(None, device_id, store)
    }

    fn fingerprint(&self, root: &str) -> Option<String> {
        fingerprint(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recovery_code_is_base32_in_groups_of_four() {
        let code = recovery_code(&[0; 32]);
        // 32 バイト = 256 ビット = 52 文字
        assert_eq!(code.replace('-', "").len(), 52);
        assert!(code.replace('-', "").chars().all(|c| c == 'A'));
        assert_eq!(code.split('-').count(), 13);
        assert_ne!(recovery_code(&[1; 32]), code);
    }
}
