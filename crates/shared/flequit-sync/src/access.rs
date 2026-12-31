//! アクセスの一覧: 置き場を読み書きできる人を、所有者が署名したもの
//!
//! 正はプロジェクトの文書のメンバーで、これはサーバが荷を配る相手を決めるための写し。
//! 中身を読めないサーバでも使えるよう、文書の外に置く。

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::{
    KeyId, KeyList, KeyRole, PublicKey, SecretKey, SignedDocumentId,
};
use flequit_model::types::id_types::UserId;
use flequit_model::types::project_types::MemberRole;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ContentMode, SpaceId, SyncError};

/// 署名するバイト列の先頭。変更や鍵の一覧の項目への署名と取り違えないようにする
const DOMAIN: &[u8] = b"flequit/access-list/v1\0";
const VERSION: u32 = 1;

/// サーバから見た人。`UserId` は他人にも見えて名乗れるため、指紋の起点と組で決める
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Principal {
    pub user: UserId,
    pub root: KeyId,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AccessMember {
    pub principal: Principal,
    pub role: MemberRole,
}

/// 封をする鍵の世代と、その鍵の照合値
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KeyEpoch {
    pub epoch: u32,
    pub commitment: [u8; 32],
}

/// 署名する前の一覧の中身
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AccessListDraft {
    pub space: SpaceId,
    pub doc: SignedDocumentId,
    pub owner: Principal,
    /// 所有者を除くメンバー
    pub members: Vec<AccessMember>,
    pub content: ContentMode,
    /// `content` が `Sealed` のときだけある
    pub key_epoch: Option<KeyEpoch>,
}

/// 署名したアクセスの一覧
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AccessList {
    pub access: AccessListDraft,
    /// 置き場の中の連番（0 から）
    pub seq: u64,
    /// 直前の一覧のハッシュ。`seq` が 0 のときは無い
    pub prev: Option<[u8; 32]>,
    /// 署名した鍵。直前の一覧での所有者の端末鍵
    pub key: KeyId,
    pub sig: [u8; 64],
}

impl AccessList {
    /// `previous` に続く一覧を作って署名する。メンバーは決まった順に並べ直す
    pub fn sign(
        secret: &SecretKey,
        previous: Option<&AccessList>,
        mut access: AccessListDraft,
    ) -> Result<Self, SyncError> {
        access.members.sort_by_key(|member| member.principal);
        let mut list = Self {
            access,
            seq: previous.map_or(0, |previous| previous.seq + 1),
            prev: previous.map(Self::hash),
            key: secret.key_id(),
            sig: [0; 64],
        };
        list.check()?;
        list.sig = secret.sign(&list.signed_bytes());
        Ok(list)
    }

    /// 署名によらず、一覧として成り立っているか
    fn check(&self) -> Result<(), SyncError> {
        let malformed = |what: &str| Err(SyncError::Malformed(format!("access list: {what}")));
        let access = &self.access;
        if (self.seq == 0) != self.prev.is_none() {
            return malformed("only the first list has no previous hash");
        }
        if !access
            .members
            .is_sorted_by(|left, right| left.principal < right.principal)
        {
            return malformed("the members are not in order, or one appears twice");
        }
        if access
            .members
            .iter()
            .any(|member| member.principal == access.owner || member.role == MemberRole::Owner)
        {
            return malformed("the owner is listed as a member");
        }
        if (access.content == ContentMode::Sealed) != access.key_epoch.is_some() {
            return malformed("a key epoch belongs to sealed content, and only to it");
        }
        Ok(())
    }

    /// `previous` のすぐ後に続くものか（同じ置き場・同じ文書で、連番とハッシュがつながる）
    pub fn follows(&self, previous: Option<&AccessList>) -> bool {
        match previous {
            None => self.seq == 0,
            Some(previous) => {
                self.access.space == previous.access.space
                    && self.access.doc == previous.access.doc
                    && previous.seq.checked_add(1) == Some(self.seq)
                    && self.prev == Some(previous.hash())
            }
        }
    }

    /// 署名が `public` のもので正しいか（鍵 ID の一致も確かめる）
    pub fn verify(&self, public: &PublicKey) -> bool {
        public.key_id() == self.key && public.verify(&self.signed_bytes(), &self.sig)
    }

    /// `keys` の人の鍵の、正しい署名があるか。失効した鍵の署名も認める
    ///
    /// Web のためにサーバへ委ねた鍵の署名は、中身を読める方式の一覧だけで認める。方式を変える一覧は、呼び出す側が
    /// 端末鍵の署名（[`Self::is_from_device_of`]）を求める。
    pub fn is_from(&self, keys: &KeyList) -> bool {
        keys.key(&self.key).is_some_and(|key| {
            let may_sign = match key.role {
                KeyRole::Device => true,
                KeyRole::Server => self.access.content == ContentMode::Readable,
                KeyRole::Recovery => false,
            };
            may_sign && self.verify(&key.public_key)
        })
    }

    /// `keys` の人の端末鍵の、正しい署名があるか。失効した鍵の署名も認める
    pub fn is_from_device_of(&self, keys: &KeyList) -> bool {
        keys.key(&self.key)
            .is_some_and(|key| key.role == KeyRole::Device && self.verify(&key.public_key))
    }

    /// `principal` の役割。載っていなければ `None`
    pub fn role_of(&self, principal: &Principal) -> Option<MemberRole> {
        if *principal == self.access.owner {
            return Some(MemberRole::Owner);
        }
        self.access
            .members
            .iter()
            .find(|member| member.principal == *principal)
            .map(|member| member.role)
    }

    /// 次の一覧の `prev` に入れるハッシュ: 署名するバイト列と署名の SHA-256
    pub fn hash(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.signed_bytes());
        hasher.update(self.sig);
        hasher.finalize().into()
    }

    /// 署名するバイト列（`server-sync.md`「アクセスの一覧」の表の順。整数はビッグエンディアン）
    pub fn signed_bytes(&self) -> Vec<u8> {
        let access = &self.access;
        let mut bytes = Vec::with_capacity(DOMAIN.len() + 193 + 49 * access.members.len());
        bytes.extend_from_slice(DOMAIN);
        bytes.extend_from_slice(access.space.0.as_bytes());
        bytes.extend_from_slice(&access.doc.0);
        bytes.extend_from_slice(&self.seq.to_be_bytes());
        bytes.extend_from_slice(&self.prev.unwrap_or([0; 32]));
        push_principal(&mut bytes, &access.owner);
        bytes.extend_from_slice(&(access.members.len() as u32).to_be_bytes());
        for member in &access.members {
            push_principal(&mut bytes, &member.principal);
            bytes.push(match member.role {
                MemberRole::Owner => 0x01,
                MemberRole::Editor => 0x02,
                MemberRole::Viewer => 0x03,
                MemberRole::Commenter => 0x04,
            });
        }
        bytes.push(match access.content {
            ContentMode::Readable => 0x01,
            ContentMode::Sealed => 0x02,
        });
        let key_epoch = access.key_epoch.unwrap_or(KeyEpoch {
            epoch: 0,
            commitment: [0; 32],
        });
        bytes.extend_from_slice(&key_epoch.epoch.to_be_bytes());
        bytes.extend_from_slice(&key_epoch.commitment);
        bytes.extend_from_slice(&self.key.0);
        bytes
    }

    pub fn to_json(&self) -> String {
        let access = &self.access;
        let wire = Wire {
            v: VERSION,
            space: access.space,
            doc: access.doc.to_hex(),
            seq: self.seq,
            prev: self.prev.map(hex::encode).unwrap_or_default(),
            owner: WirePrincipal::from(&access.owner),
            members: access
                .members
                .iter()
                .map(|member| WireMember {
                    user: member.principal.user.as_str(),
                    root: member.principal.root.to_hex(),
                    role: member.role.as_str().to_string(),
                })
                .collect(),
            content: access.content,
            key_epoch: access.key_epoch.map(|key| WireEpoch {
                epoch: key.epoch,
                commitment: hex::encode(key.commitment),
            }),
            key: self.key.to_hex(),
            sig: URL_SAFE_NO_PAD.encode(self.sig),
        };
        serde_json::to_string(&wire).expect("an access list always serializes")
    }

    pub fn from_json(text: &str) -> Result<Self, SyncError> {
        let wire: Wire =
            serde_json::from_str(text).map_err(|e| SyncError::Malformed(e.to_string()))?;
        if wire.v != VERSION {
            return Err(SyncError::Malformed(format!(
                "unsupported access list version {}",
                wire.v
            )));
        }
        let list = Self {
            access: AccessListDraft {
                space: wire.space,
                doc: SignedDocumentId::from_hex(&wire.doc)?,
                owner: principal(&wire.owner.user, &wire.owner.root)?,
                members: wire
                    .members
                    .iter()
                    .map(|member| {
                        Ok(AccessMember {
                            principal: principal(&member.user, &member.root)?,
                            role: MemberRole::parse(&member.role).ok_or_else(|| {
                                SyncError::Malformed(format!("unknown role {:?}", member.role))
                            })?,
                        })
                    })
                    .collect::<Result<_, SyncError>>()?,
                content: wire.content,
                key_epoch: wire
                    .key_epoch
                    .map(|key| {
                        Ok::<_, SyncError>(KeyEpoch {
                            epoch: key.epoch,
                            commitment: fixed(&key.commitment)?,
                        })
                    })
                    .transpose()?,
            },
            seq: wire.seq,
            prev: match wire.prev.as_str() {
                "" => None,
                prev => Some(fixed(prev)?),
            },
            key: KeyId::from_hex(&wire.key)?,
            sig: URL_SAFE_NO_PAD
                .decode(&wire.sig)
                .ok()
                .and_then(|sig| sig.try_into().ok())
                .ok_or_else(|| SyncError::Malformed("sig: expected 64 bytes".into()))?,
        };
        list.check()?;
        Ok(list)
    }
}

fn push_principal(bytes: &mut Vec<u8>, principal: &Principal) {
    bytes.extend_from_slice(principal.user.0.as_bytes());
    bytes.extend_from_slice(&principal.root.0);
}

fn principal(user: &str, root: &str) -> Result<Principal, SyncError> {
    Ok(Principal {
        user: UserId::try_from_str(user).map_err(|e| SyncError::Malformed(format!("user: {e}")))?,
        root: KeyId::from_hex(root)?,
    })
}

fn fixed(value: &str) -> Result<[u8; 32], SyncError> {
    hex::decode(value)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| SyncError::Malformed("expected 32 bytes in hex".into()))
}

/// 送受信と保存の形。署名はこの JSON ではなく `signed_bytes` に対して行う
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    v: u32,
    space: SpaceId,
    doc: String,
    seq: u64,
    prev: String,
    owner: WirePrincipal,
    members: Vec<WireMember>,
    content: ContentMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key_epoch: Option<WireEpoch>,
    key: String,
    sig: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WirePrincipal {
    user: String,
    root: String,
}

impl From<&Principal> for WirePrincipal {
    fn from(principal: &Principal) -> Self {
        Self {
            user: principal.user.as_str(),
            root: principal.root.to_hex(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireMember {
    user: String,
    root: String,
    role: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireEpoch {
    epoch: u32,
    commitment: String,
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use flequit_infrastructure_automerge::signatures::KeyEntry;

    use super::*;

    fn person() -> Principal {
        Principal {
            user: UserId::new(),
            root: SecretKey::generate().key_id(),
        }
    }

    fn member(role: MemberRole) -> AccessMember {
        AccessMember {
            principal: person(),
            role,
        }
    }

    fn draft(members: Vec<AccessMember>) -> AccessListDraft {
        AccessListDraft {
            space: SpaceId(Uuid::from_bytes([1; 16])),
            doc: SignedDocumentId([2; 16]),
            owner: person(),
            members,
            content: ContentMode::Readable,
            key_epoch: None,
        }
    }

    #[test]
    fn a_signed_list_survives_json_and_names_the_roles() {
        let key = SecretKey::generate();
        let editor = member(MemberRole::Editor);
        let mut draft = draft(vec![editor, member(MemberRole::Viewer)]);
        draft.content = ContentMode::Sealed;
        draft.key_epoch = Some(KeyEpoch {
            epoch: 3,
            commitment: [9; 32],
        });
        let list = AccessList::sign(&key, None, draft).unwrap();

        let read = AccessList::from_json(&list.to_json()).unwrap();

        assert_eq!(read, list);
        assert!(read.verify(&key.public_key()));
        assert!(!read.verify(&SecretKey::generate().public_key()));
        assert_eq!(read.role_of(&editor.principal), Some(MemberRole::Editor));
        assert_eq!(read.role_of(&list.access.owner), Some(MemberRole::Owner));
        // 同じ `UserId` でも、起点が違えば別の人
        let impostor = Principal {
            root: SecretKey::generate().key_id(),
            ..editor.principal
        };
        assert_eq!(read.role_of(&impostor), None);
    }

    #[test]
    fn any_changed_field_breaks_the_signature() {
        let key = SecretKey::generate();
        let list = AccessList::sign(&key, None, draft(vec![member(MemberRole::Viewer)])).unwrap();
        let changes: [fn(&mut AccessList); 6] = [
            |list| list.access.space = SpaceId(Uuid::from_bytes([7; 16])),
            |list| list.access.doc = SignedDocumentId([7; 16]),
            |list| list.access.owner = person(),
            |list| list.access.members[0].role = MemberRole::Editor,
            |list| list.access.content = ContentMode::Sealed,
            |list| list.seq = 1,
        ];
        for (index, change) in changes.iter().enumerate() {
            let mut changed = list.clone();
            change(&mut changed);
            assert!(!changed.verify(&key.public_key()), "change {index}");
        }
    }

    #[test]
    fn lists_form_a_chain() {
        let key = SecretKey::generate();
        let access = draft(Vec::new());
        let first = AccessList::sign(&key, None, access.clone()).unwrap();
        let second = AccessList::sign(&key, Some(&first), access.clone()).unwrap();
        let mut other_access = access;
        other_access.members.push(member(MemberRole::Editor));
        let other = AccessList::sign(&key, None, other_access).unwrap();

        assert!(first.follows(None));
        assert!(second.follows(Some(&first)));
        assert!(!second.follows(None));
        assert!(!second.follows(Some(&other)));
        assert!(!first.follows(Some(&first)));
    }

    #[test]
    fn a_list_that_contradicts_itself_is_refused() {
        let key = SecretKey::generate();
        let mut owner_as_member = draft(Vec::new());
        owner_as_member.members.push(AccessMember {
            principal: owner_as_member.owner,
            role: MemberRole::Editor,
        });
        let twice = member(MemberRole::Editor);
        let mut sealed_without_key = draft(Vec::new());
        sealed_without_key.content = ContentMode::Sealed;
        for access in [
            owner_as_member,
            draft(vec![twice, twice]),
            draft(vec![member(MemberRole::Owner)]),
            sealed_without_key,
        ] {
            assert!(AccessList::sign(&key, None, access).is_err());
        }
    }

    #[test]
    fn a_delegated_key_signs_readable_lists_only() {
        let user = UserId::new();
        let [recovery, device, server] = [(); 3].map(|()| SecretKey::generate());
        let entries = [
            KeyEntry::root(user, &recovery),
            KeyEntry::add(user, KeyRole::Device, device.public_key(), &recovery),
            KeyEntry::add(user, KeyRole::Server, server.public_key(), &device),
        ];
        let keys = KeyList::evaluate(user, recovery.key_id(), &entries);
        let readable = AccessListDraft {
            content: ContentMode::Readable,
            key_epoch: None,
            ..draft(Vec::new())
        };
        let sealed = AccessListDraft {
            content: ContentMode::Sealed,
            key_epoch: Some(KeyEpoch {
                epoch: 1,
                commitment: [7; 32],
            }),
            ..readable.clone()
        };
        let signed = |key: &SecretKey, access: &AccessListDraft| {
            let list = AccessList::sign(key, None, access.clone()).unwrap();
            (list.is_from(&keys), list.is_from_device_of(&keys))
        };
        assert_eq!(signed(&device, &readable), (true, true));
        assert_eq!(signed(&device, &sealed), (true, true));
        assert_eq!(signed(&server, &readable), (true, false));
        assert_eq!(signed(&server, &sealed), (false, false));
        assert_eq!(signed(&recovery, &readable), (false, false));
        assert_eq!(signed(&SecretKey::generate(), &readable), (false, false));
    }
}
