//! [`SigningPort`] の実装: 鍵の生成、復旧鍵の文字列、端末鍵の有効化
//!
//! 設計: `docs/ja/develop/design/data/change-signatures.md`

use flequit_infrastructure_automerge::infrastructure::signing::SigningState;
use std::collections::BTreeMap;
use std::path::Path;

use flequit_automerge::signatures::{
    KeyEntry, KeyEntryOp, KeyId, KeyRole, PublicKey, SecretKey, SignatureLog, SignedDocumentId,
    confirmation_code, valid_prefix,
};
use flequit_core::ports::signing::{
    DeviceKey, NewSigningIdentity, SecretStore, SigningPort, device_key_secret_name,
    receive_key_secret_name,
};
use flequit_model::types::id_types::{DeviceId, UserId};
use flequit_repository::RepositoryError;
use flequit_sync::ReceiveSecret;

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
        recovery_receive_entry(user_id, &recovery),
        device_receive_entry(user_id, device_id, &device, store)?,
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
        device_public_key: hex::encode(device.public_key().as_bytes()),
    })
}

fn recovery_receive_entry(user_id: &UserId, recovery: &SecretKey) -> String {
    let secret = ReceiveSecret::from_recovery(&recovery.to_bytes());
    KeyEntry::receive(*user_id, secret.public_key(), recovery).to_json()
}

/// 端末 `device` の受け取り鍵を公開する項目。秘密の方が `store` に無ければ作る
fn device_receive_entry<S: SecretStore>(
    user_id: &UserId,
    device_id: &DeviceId,
    device: &SecretKey,
    store: &S,
) -> Result<String, RepositoryError> {
    let secret = match receive_secret(device_id, store)? {
        Some(secret) => secret,
        None => {
            let secret = ReceiveSecret::generate();
            store
                .write_secret(&receive_key_secret_name(device_id), secret.as_bytes())
                .map_err(|error| {
                    RepositoryError::IOError(format!("could not store the receive key: {error}"))
                })?;
            secret
        }
    };
    Ok(KeyEntry::receive(*user_id, secret.public_key(), device).to_json())
}

/// `store` にある、この端末の受け取り鍵
pub(super) fn receive_secret<S: SecretStore>(
    device_id: &DeviceId,
    store: &S,
) -> Result<Option<ReceiveSecret>, RepositoryError> {
    read_key(&receive_key_secret_name(device_id), store)
        .map(|secret| secret.map(ReceiveSecret::from_bytes))
}

fn read_key<S: SecretStore>(name: &str, store: &S) -> Result<Option<[u8; 32]>, RepositoryError> {
    store
        .read_secret(name)
        .map_err(|error| {
            RepositoryError::IOError(format!("could not read the device key: {error}"))
        })?
        .map(|secret| {
            secret.try_into().map_err(|_| {
                RepositoryError::ConversionError("the stored device key is malformed".into())
            })
        })
        .transpose()
}

/// `store` にある、この端末の端末鍵
pub(super) fn device_key<S: SecretStore>(
    device_id: &DeviceId,
    store: &S,
) -> Result<Option<SecretKey>, RepositoryError> {
    read_key(&device_key_secret_name(device_id), store)
        .map(|secret| secret.map(|bytes| SecretKey::from_bytes(&bytes)))
}

pub(super) fn receive_key_entry<S: SecretStore>(
    user_id: &UserId,
    device_id: &DeviceId,
    store: &S,
) -> Result<Option<String>, RepositoryError> {
    device_key(device_id, store)?
        .map(|device| device_receive_entry(user_id, device_id, &device, store))
        .transpose()
}

fn is_receive_key_of(user_id: &UserId, public_key: &str, entry: &str) -> bool {
    let (Ok(public), Ok(entry)) = (public_key_from_hex(public_key), KeyEntry::from_json(entry))
    else {
        return false;
    };
    entry.user == *user_id
        && matches!(entry.op, KeyEntryOp::Receive { .. })
        && entry.verify(&public)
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
    let Some(key) = device_key(device_id, store)? else {
        return Ok(false);
    };
    signing.activate(key);
    Ok(true)
}

fn fingerprint(root: &str) -> Option<String> {
    KeyId::from_hex(root).ok().map(|id| id.fingerprint())
}

fn internal(message: impl Into<String>) -> RepositoryError {
    RepositoryError::InvalidOperation(message.into())
}

fn public_key_from_hex(value: &str) -> Result<PublicKey, RepositoryError> {
    let bytes: [u8; 32] = hex::decode(value)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| internal("malformed public key"))?;
    PublicKey::from_bytes(&bytes).map_err(|e| internal(e.to_string()))
}

fn store_new_device_key<S: SecretStore>(
    device_id: &DeviceId,
    store: &S,
) -> Result<String, RepositoryError> {
    let key = SecretKey::generate();
    store
        .write_secret(&device_key_secret_name(device_id), &key.to_bytes())
        .map_err(|error| {
            RepositoryError::IOError(format!("could not store the device key: {error}"))
        })?;
    Ok(hex::encode(key.public_key().as_bytes()))
}

fn active_key(
    signing: Option<&SigningState>,
) -> Result<std::sync::Arc<SecretKey>, RepositoryError> {
    signing
        .and_then(SigningState::key)
        .ok_or_else(|| internal("this device has no signing key yet"))
}

fn approve(
    signing: Option<&SigningState>,
    user_id: &UserId,
    role: KeyRole,
    public_key: &str,
) -> Result<String, RepositoryError> {
    let key = active_key(signing)?;
    let public = public_key_from_hex(public_key)?;
    Ok(KeyEntry::add(*user_id, role, public, &key).to_json())
}

fn approve_with_recovery(
    user_id: &UserId,
    root: &str,
    code: &str,
    public_key: &str,
) -> Result<String, RepositoryError> {
    let recovery = recovery_key(root, code)?;
    let public = public_key_from_hex(public_key)?;
    Ok(KeyEntry::add(*user_id, KeyRole::Device, public, &recovery).to_json())
}

/// 人が入力した復旧鍵。起点 `root` のものでなければエラー
pub(super) fn recovery_key(root: &str, code: &str) -> Result<SecretKey, RepositoryError> {
    let secret =
        decode_recovery_code(code).ok_or_else(|| internal("the recovery key is malformed"))?;
    let recovery = SecretKey::from_bytes(&secret);
    if recovery.key_id().to_hex() != root {
        return Err(RepositoryError::ValidationError(
            "the recovery key does not belong to this user".to_string(),
        ));
    }
    Ok(recovery)
}

/// 失効の境目: 手元にある、その鍵の記録の文書ごとの最後の連番
fn revoke(
    signing: Option<&SigningState>,
    automerge_dir: Option<&Path>,
    user_id: &UserId,
    key_id: &str,
) -> Result<String, RepositoryError> {
    let key = active_key(signing)?;
    let target = KeyId::from_hex(key_id).map_err(|e| internal(e.to_string()))?;
    if target == key.key_id() {
        return Err(RepositoryError::ValidationError(
            "this device cannot revoke its own key".to_string(),
        ));
    }
    let mut cutoff = BTreeMap::new();
    if let Some(dir) = automerge_dir
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".sigs") else {
                continue;
            };
            let log = SignatureLog::new(&entry.path(), target);
            let Ok(records) = log.read() else { continue };
            let doc = SignedDocumentId::for_filename(&format!("{stem}.automerge"));
            // 鎖として正しい所まで（公開鍵は記録からは分からないので、連番の連続だけを見る）
            let last = records
                .iter()
                .enumerate()
                .take_while(|(index, record)| record.seq == *index as u64 && record.doc == doc)
                .last()
                .map(|(_, record)| record.seq);
            if let Some(last) = last {
                cutoff.insert(doc, last);
            }
        }
    }
    let _ = valid_prefix; // 公開鍵が分かる取り込み側で鎖と署名を確かめる
    Ok(KeyEntry::revoke(*user_id, target, cutoff, &key).to_json())
}

fn describe(
    signing: Option<&SigningState>,
    user_id: &UserId,
    root: &str,
    entries: &[String],
) -> Vec<DeviceKey> {
    let Some(list) = crate::folder_sync::evaluate_key_list(*user_id, root, entries) else {
        return Vec::new();
    };
    let mine = signing.and_then(SigningState::key).map(|key| key.key_id());
    let mut keys: Vec<DeviceKey> = list
        .keys()
        .map(|(id, valid)| DeviceKey {
            key_id: id.to_hex(),
            fingerprint: id.fingerprint(),
            role: match valid.role {
                KeyRole::Device => "device",
                KeyRole::Server => "server",
                KeyRole::Recovery => "recovery",
            }
            .to_string(),
            revoked: valid.cutoff.is_some(),
            this_device: Some(*id) == mine,
        })
        .collect();
    keys.sort_by(|a, b| (&a.role, &a.fingerprint).cmp(&(&b.role, &b.fingerprint)));
    keys
}

fn code(root: &str, public_key: &str) -> Option<String> {
    let root = KeyId::from_hex(root).ok()?;
    let public = public_key_from_hex(public_key).ok()?;
    Some(confirmation_code(&root, &public))
}

/// [`recovery_code`] を 32 バイトに戻す（区切りと大文字小文字は問わない）
pub fn decode_recovery_code(code: &str) -> Option<[u8; 32]> {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut buffer: u32 = 0;
    let mut bits = 0;
    let mut out = Vec::with_capacity(32);
    for ch in code.chars().filter(|ch| !ch.is_whitespace() && *ch != '-') {
        let value = ALPHABET
            .iter()
            .position(|&c| c == ch.to_ascii_uppercase() as u8)? as u32;
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    out.try_into().ok()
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

impl InfrastructureRepositories {
    pub(crate) fn signing_state(&self) -> Option<&SigningState> {
        self.unified_manager
            .automerge_sync()
            .map(|processor| processor.targets().signing())
    }

    pub(crate) fn automerge_dir(&self) -> Option<&Path> {
        self.unified_manager.automerge_dir()
    }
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
        activate(self.signing_state(), device_id, store)
    }

    fn fingerprint(&self, root: &str) -> Option<String> {
        fingerprint(root)
    }
    fn create_device_key<S: SecretStore>(
        &self,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<String, RepositoryError> {
        store_new_device_key(device_id, store)
    }

    fn approve_device_key(
        &self,
        user_id: &UserId,
        public_key: &str,
    ) -> Result<String, RepositoryError> {
        approve(self.signing_state(), user_id, KeyRole::Device, public_key)
    }

    fn approve_server_key(
        &self,
        user_id: &UserId,
        public_key: &str,
    ) -> Result<String, RepositoryError> {
        approve(self.signing_state(), user_id, KeyRole::Server, public_key)
    }

    fn approve_with_recovery(
        &self,
        user_id: &UserId,
        root: &str,
        recovery_code: &str,
        public_key: &str,
    ) -> Result<String, RepositoryError> {
        approve_with_recovery(user_id, root, recovery_code, public_key)
    }

    fn receive_key_entry<S: SecretStore>(
        &self,
        user_id: &UserId,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<Option<String>, RepositoryError> {
        receive_key_entry(user_id, device_id, store)
    }

    fn recovery_receive_key_entry(
        &self,
        user_id: &UserId,
        root: &str,
        recovery_code: &str,
    ) -> Result<String, RepositoryError> {
        let recovery = recovery_key(root, recovery_code)?;
        Ok(recovery_receive_entry(user_id, &recovery))
    }

    fn is_receive_key_of(&self, user_id: &UserId, public_key: &str, entry: &str) -> bool {
        is_receive_key_of(user_id, public_key, entry)
    }

    fn has_recovery_receive_key(&self, user_id: &UserId, root: &str, entries: &[String]) -> bool {
        crate::folder_sync::evaluate_key_list(*user_id, root, entries)
            .is_some_and(|list| list.has_receive_key_of(&list.root))
    }

    fn revoke_device_key(&self, user_id: &UserId, key_id: &str) -> Result<String, RepositoryError> {
        revoke(self.signing_state(), self.automerge_dir(), user_id, key_id)
    }

    fn describe_keys(&self, user_id: &UserId, root: &str, entries: &[String]) -> Vec<DeviceKey> {
        describe(self.signing_state(), user_id, root, entries)
    }

    fn confirmation_code(&self, root: &str, public_key: &str) -> Option<String> {
        code(root, public_key)
    }

    fn key_id_of(&self, public_key: &str) -> Option<String> {
        public_key_from_hex(public_key)
            .ok()
            .map(|key| key.key_id().to_hex())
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
    fn create_device_key<S: SecretStore>(
        &self,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<String, RepositoryError> {
        store_new_device_key(device_id, store)
    }

    fn approve_device_key(
        &self,
        user_id: &UserId,
        public_key: &str,
    ) -> Result<String, RepositoryError> {
        approve(None, user_id, KeyRole::Device, public_key)
    }

    fn approve_server_key(
        &self,
        user_id: &UserId,
        public_key: &str,
    ) -> Result<String, RepositoryError> {
        approve(None, user_id, KeyRole::Server, public_key)
    }

    fn approve_with_recovery(
        &self,
        user_id: &UserId,
        root: &str,
        recovery_code: &str,
        public_key: &str,
    ) -> Result<String, RepositoryError> {
        approve_with_recovery(user_id, root, recovery_code, public_key)
    }

    fn receive_key_entry<S: SecretStore>(
        &self,
        user_id: &UserId,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<Option<String>, RepositoryError> {
        receive_key_entry(user_id, device_id, store)
    }

    fn recovery_receive_key_entry(
        &self,
        user_id: &UserId,
        root: &str,
        recovery_code: &str,
    ) -> Result<String, RepositoryError> {
        let recovery = recovery_key(root, recovery_code)?;
        Ok(recovery_receive_entry(user_id, &recovery))
    }

    fn is_receive_key_of(&self, user_id: &UserId, public_key: &str, entry: &str) -> bool {
        is_receive_key_of(user_id, public_key, entry)
    }

    fn has_recovery_receive_key(&self, user_id: &UserId, root: &str, entries: &[String]) -> bool {
        crate::folder_sync::evaluate_key_list(*user_id, root, entries)
            .is_some_and(|list| list.has_receive_key_of(&list.root))
    }

    fn revoke_device_key(&self, user_id: &UserId, key_id: &str) -> Result<String, RepositoryError> {
        revoke(None, None, user_id, key_id)
    }

    fn describe_keys(&self, user_id: &UserId, root: &str, entries: &[String]) -> Vec<DeviceKey> {
        describe(None, user_id, root, entries)
    }

    fn confirmation_code(&self, root: &str, public_key: &str) -> Option<String> {
        code(root, public_key)
    }

    fn key_id_of(&self, public_key: &str) -> Option<String> {
        public_key_from_hex(public_key)
            .ok()
            .map(|key| key.key_id().to_hex())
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

    #[test]
    fn a_recovery_code_decodes_back_to_its_key() {
        let secret: [u8; 32] = std::array::from_fn(|i| i as u8 * 7);
        let code = recovery_code(&secret);
        assert_eq!(decode_recovery_code(&code), Some(secret));
        assert_eq!(
            decode_recovery_code(&code.to_lowercase().replace('-', " ")),
            Some(secret)
        );
        assert_eq!(decode_recovery_code("ABC"), None);
    }
}
