//! 方式の変更で、切り替えた後の鍵を端末が使えると確かめた報告

use flequit_infrastructure_automerge::signatures::{KeyId, PublicKey, SecretKey};

use crate::SpaceId;

const DOMAIN: &[u8] = b"flequit/mode-change-report/v1\0";

/// 預けてある包みを開け、照合値が合い、写しの荷を開けたことの報告
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ChangeReport {
    /// 切り替えたときに有効になる一覧のハッシュ
    pub list: [u8; 32],
    /// 開けた荷の通し番号。荷が無ければ 0
    pub opened: u64,
    pub key: KeyId,
    pub sig: [u8; 64],
}

impl ChangeReport {
    pub fn sign(secret: &SecretKey, space: SpaceId, list: [u8; 32], opened: u64) -> Self {
        let key = secret.key_id();
        Self {
            list,
            opened,
            key,
            sig: secret.sign(&signed_bytes(space, &list, opened, &key)),
        }
    }

    pub fn verify(&self, space: SpaceId, public: &PublicKey) -> bool {
        public.key_id() == self.key
            && public.verify(
                &signed_bytes(space, &self.list, self.opened, &self.key),
                &self.sig,
            )
    }
}

fn signed_bytes(space: SpaceId, list: &[u8; 32], opened: u64, key: &KeyId) -> Vec<u8> {
    let mut bytes = DOMAIN.to_vec();
    bytes.extend_from_slice(space.0.as_bytes());
    bytes.extend_from_slice(list);
    bytes.extend_from_slice(&opened.to_be_bytes());
    bytes.extend_from_slice(&key.0);
    bytes
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn a_report_holds_for_one_list_in_one_space() {
        let device = SecretKey::generate();
        let space = SpaceId(Uuid::new_v4());
        let report = ChangeReport::sign(&device, space, [1; 32], 5);
        assert!(report.verify(space, &device.public_key()));
        assert!(!report.verify(SpaceId(Uuid::new_v4()), &device.public_key()));
        assert!(!report.verify(space, &SecretKey::generate().public_key()));
        for changed in [
            ChangeReport {
                list: [2; 32],
                ..report.clone()
            },
            ChangeReport {
                opened: 6,
                ..report
            },
        ] {
            assert!(!changed.verify(space, &device.public_key()));
        }
    }
}
