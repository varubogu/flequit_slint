//! 署名の記録（`{文書}.sigs/{鍵 ID}.jsonl` の 1 行）

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::SignatureError;
use super::keys::{KeyId, PublicKey, SecretKey, decode_fixed};

/// 署名するバイト列の先頭。用途を分け、鍵の一覧の項目への署名と取り違えないようにする
const DOMAIN: &[u8] = b"flequit/change-signature/v1\0";
const VERSION: u32 = 1;

/// Automerge の変更のハッシュ（SHA-256）
pub type ChangeHash = [u8; 32];

/// Automerge の文書 ID（UUID の 16 バイト）
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct SignedDocumentId(pub [u8; 16]);

impl SignedDocumentId {
    /// 文書のファイル名（`project_{uuid}.automerge` 等）から決まる ID（UUID v5、OID 名前空間）
    pub fn for_filename(filename: &str) -> Self {
        Self(uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, filename.as_bytes()).into_bytes())
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(value: &str) -> Result<Self, SignatureError> {
        Ok(Self(decode_fixed(value, "document id")?))
    }
}

/// 記録の種類
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    /// この鍵の端末が作った変更
    Changes,
    /// 署名の導入前の変更を、所有者がその時点の先頭（heads）ごと引き受ける
    Adopt,
}

impl RecordKind {
    fn byte(self) -> u8 {
        match self {
            Self::Changes => 0x01,
            Self::Adopt => 0x02,
        }
    }
}

/// 署名の記録 1 件
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SignatureRecord {
    pub kind: RecordKind,
    pub doc: SignedDocumentId,
    pub key: KeyId,
    /// このファイルの中の連番（0 から）
    pub seq: u64,
    /// 直前の記録のハッシュ。`seq` が 0 のときは無い
    pub prev: Option<[u8; 32]>,
    /// `Changes` なら作った変更、`Adopt` なら引き受ける時点の先頭
    pub hashes: Vec<ChangeHash>,
    pub sig: [u8; 64],
}

impl SignatureRecord {
    /// `previous`（同じファイルの直前の記録）に続く記録を作って署名する
    pub fn sign(
        secret: &SecretKey,
        kind: RecordKind,
        doc: SignedDocumentId,
        previous: Option<&SignatureRecord>,
        hashes: Vec<ChangeHash>,
    ) -> Self {
        let mut record = Self {
            kind,
            doc,
            key: secret.key_id(),
            seq: previous.map_or(0, |previous| previous.seq + 1),
            prev: previous.map(SignatureRecord::record_hash),
            hashes,
            sig: [0; 64],
        };
        record.sig = secret.sign(&record.signed_bytes());
        record
    }

    /// 署名するバイト列（`change-signatures.md` の表の順。整数はビッグエンディアン）
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(DOMAIN.len() + 93 + 32 * self.hashes.len());
        bytes.extend_from_slice(DOMAIN);
        bytes.push(self.kind.byte());
        bytes.extend_from_slice(&self.doc.0);
        bytes.extend_from_slice(&self.key.0);
        bytes.extend_from_slice(&self.seq.to_be_bytes());
        bytes.extend_from_slice(&self.prev.unwrap_or([0; 32]));
        bytes.extend_from_slice(&(self.hashes.len() as u32).to_be_bytes());
        for hash in &self.hashes {
            bytes.extend_from_slice(hash);
        }
        bytes
    }

    /// 次の記録の `prev` に入れるハッシュ: 署名するバイト列と署名の SHA-256
    pub fn record_hash(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.signed_bytes());
        hasher.update(self.sig);
        hasher.finalize().into()
    }

    /// 署名が `public` のもので正しいか（鍵 ID の一致も確かめる）
    pub fn verify(&self, public: &PublicKey) -> bool {
        public.key_id() == self.key && public.verify(&self.signed_bytes(), &self.sig)
    }

    /// ファイルの 1 行（改行を含まない）
    pub fn to_json_line(&self) -> String {
        let wire = Wire {
            v: VERSION,
            kind: self.kind,
            doc: self.doc.to_hex(),
            key: self.key.to_hex(),
            seq: self.seq,
            prev: self.prev.map(hex::encode).unwrap_or_default(),
            hashes: self.hashes.iter().map(hex::encode).collect(),
            sig: URL_SAFE_NO_PAD.encode(self.sig),
        };
        serde_json::to_string(&wire).expect("a signature record always serializes")
    }

    pub fn from_json_line(line: &str) -> Result<Self, SignatureError> {
        let wire: Wire =
            serde_json::from_str(line).map_err(|e| SignatureError::Malformed(e.to_string()))?;
        if wire.v != VERSION {
            return Err(SignatureError::Malformed(format!(
                "unsupported record version {}",
                wire.v
            )));
        }
        let prev = match (wire.seq, wire.prev.as_str()) {
            (0, "") => None,
            (0, _) => {
                return Err(SignatureError::Malformed(
                    "the first record has a previous hash".into(),
                ));
            }
            (_, "") => {
                return Err(SignatureError::Malformed(
                    "a later record has no previous hash".into(),
                ));
            }
            (_, prev) => Some(decode_fixed(prev, "prev")?),
        };
        let sig = URL_SAFE_NO_PAD
            .decode(&wire.sig)
            .map_err(|e| SignatureError::Malformed(format!("sig: {e}")))?
            .try_into()
            .map_err(|_| SignatureError::Malformed("sig: expected 64 bytes".into()))?;
        Ok(Self {
            kind: wire.kind,
            doc: SignedDocumentId::from_hex(&wire.doc)?,
            key: KeyId::from_hex(&wire.key)?,
            seq: wire.seq,
            prev,
            hashes: wire
                .hashes
                .iter()
                .map(|hash| decode_fixed(hash, "change hash"))
                .collect::<Result<_, _>>()?,
            sig,
        })
    }
}

/// ファイルに書く形。署名はこの JSON ではなく `signed_bytes` に対して行う
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    v: u32,
    kind: RecordKind,
    doc: String,
    key: String,
    seq: u64,
    prev: String,
    hashes: Vec<String>,
    sig: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> SignedDocumentId {
        SignedDocumentId([7; 16])
    }

    #[test]
    fn the_signed_bytes_follow_the_documented_layout() {
        let key = SecretKey::generate();
        let record = SignatureRecord::sign(
            &key,
            RecordKind::Changes,
            doc(),
            None,
            vec![[1; 32], [2; 32]],
        );
        let bytes = record.signed_bytes();
        assert_eq!(DOMAIN.len(), 28);
        assert_eq!(bytes.len(), 28 + 1 + 16 + 32 + 8 + 32 + 4 + 2 * 32);
        assert_eq!(&bytes[..28], DOMAIN);
        assert_eq!(bytes[28], 0x01);
        assert_eq!(&bytes[29..45], &[7; 16]);
        assert_eq!(&bytes[45..77], &key.key_id().0);
        assert_eq!(&bytes[77..85], &0u64.to_be_bytes());
        assert_eq!(&bytes[85..117], &[0; 32]);
        assert_eq!(&bytes[117..121], &2u32.to_be_bytes());
    }

    #[test]
    fn a_record_round_trips_through_its_json_line_and_still_verifies() {
        let key = SecretKey::generate();
        let first = SignatureRecord::sign(&key, RecordKind::Changes, doc(), None, vec![[1; 32]]);
        let second = SignatureRecord::sign(
            &key,
            RecordKind::Changes,
            doc(),
            Some(&first),
            vec![[2; 32]],
        );
        for record in [&first, &second] {
            let parsed = SignatureRecord::from_json_line(&record.to_json_line()).unwrap();
            assert_eq!(&parsed, record);
            assert!(parsed.verify(&key.public_key()));
        }
        assert_eq!(second.seq, 1);
        assert_eq!(second.prev, Some(first.record_hash()));
    }

    #[test]
    fn a_tampered_record_does_not_verify() {
        let key = SecretKey::generate();
        let mut record =
            SignatureRecord::sign(&key, RecordKind::Changes, doc(), None, vec![[1; 32]]);
        record.hashes[0] = [9; 32];
        assert!(!record.verify(&key.public_key()));
        let other = SecretKey::generate();
        let record = SignatureRecord::sign(&key, RecordKind::Changes, doc(), None, vec![[1; 32]]);
        assert!(
            !record.verify(&other.public_key()),
            "another key must not verify it"
        );
    }

    #[test]
    fn malformed_lines_are_refused() {
        let key = SecretKey::generate();
        let line =
            SignatureRecord::sign(&key, RecordKind::Adopt, doc(), None, vec![]).to_json_line();
        assert!(SignatureRecord::from_json_line(&line.replace("\"v\":1", "\"v\":2")).is_err());
        assert!(SignatureRecord::from_json_line(&line.replace("\"seq\":0", "\"seq\":3")).is_err());
        assert!(SignatureRecord::from_json_line("{not json").is_err());
        assert!(SignatureRecord::from_json_line(&line.replace("}", ",\"extra\":1}")).is_err());
    }
}
