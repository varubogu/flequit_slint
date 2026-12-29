//! 荷: 署名の記録 1 件と、その記録が指す変更

use std::collections::{BTreeSet, HashSet};

use automerge::{Automerge, Change, ReadDoc};
use flequit_infrastructure_automerge::signatures::{ChangeHash, RecordKind, SignatureRecord};

use crate::{ContentMode, SyncError};

/// 荷の本体
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ItemBody {
    /// 変更のバイト列を並べたもの（[`encode_changes`]）
    Readable(Vec<u8>),
    /// 端末が封をしたもの。`epoch` は封じた鍵の世代
    Sealed { epoch: u32, bytes: Vec<u8> },
}

impl ItemBody {
    pub fn mode(&self) -> ContentMode {
        match self {
            Self::Readable(_) => ContentMode::Readable,
            Self::Sealed { .. } => ContentMode::Sealed,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Readable(bytes) | Self::Sealed { bytes, .. } => bytes,
        }
    }
}

/// 送受信と保存の単位
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Item {
    pub record: SignatureRecord,
    pub body: ItemBody,
}

impl Item {
    /// 封をしない荷。`changes` は、`Changes` なら記録が指す変更すべて、`Adopt` なら引き受けた先頭と
    /// その祖先のうち、どの記録にも無いもの
    pub fn readable<B: AsRef<[u8]>>(
        record: SignatureRecord,
        changes: &[B],
    ) -> Result<Self, SyncError> {
        let item = Self {
            record,
            body: ItemBody::Readable(encode_changes(changes)),
        };
        item.check_readable()?;
        Ok(item)
    }

    /// 本体の変更のハッシュを計算し直して、記録と突き合わせる。封をした荷は中を見られないので拒む
    ///
    /// 引き受け（`Adopt`）の記録は先頭だけを指すため、変更として読めることだけを確かめる。
    /// 何を引き受けたかは、履歴の全体を持つ受け取る側で決まる。
    pub fn check_readable(&self) -> Result<(), SyncError> {
        let ItemBody::Readable(bytes) = &self.body else {
            return Err(SyncError::Malformed("the item is sealed".into()));
        };
        let changes = decode_changes(bytes)?;
        let mut hashes: HashSet<ChangeHash> = HashSet::with_capacity(changes.len());
        for bytes in &changes {
            let change = Change::from_bytes(bytes.to_vec())
                .map_err(|e| SyncError::Malformed(format!("change: {e}")))?;
            if !hashes.insert(change.hash().0) {
                return Err(SyncError::Malformed("a change appears twice".into()));
            }
        }
        if self.record.kind == RecordKind::Changes {
            let named: HashSet<ChangeHash> = self.record.hashes.iter().copied().collect();
            if named != hashes {
                return Err(SyncError::ChangesMismatch);
            }
        }
        Ok(())
    }
}

/// 変更を 1 つのバイト列に並べる: 変更ごとに、長さ（u32、ビッグエンディアン）と中身
pub fn encode_changes<B: AsRef<[u8]>>(changes: &[B]) -> Vec<u8> {
    let total = changes.iter().map(|change| 4 + change.as_ref().len()).sum();
    let mut bytes = Vec::with_capacity(total);
    for change in changes {
        let change = change.as_ref();
        let length = u32::try_from(change.len()).expect("a change is smaller than 4 GiB");
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(change);
    }
    bytes
}

/// [`encode_changes`] の逆。長さが合わなければ失敗する
pub fn decode_changes(mut bytes: &[u8]) -> Result<Vec<&[u8]>, SyncError> {
    let cut_short = || SyncError::Malformed("the changes are cut short".into());
    let mut changes = Vec::new();
    while !bytes.is_empty() {
        let (length, rest) = bytes.split_first_chunk::<4>().ok_or_else(cut_short)?;
        let length = usize::try_from(u32::from_be_bytes(*length)).map_err(|_| cut_short())?;
        let (change, rest) = rest.split_at_checked(length).ok_or_else(cut_short)?;
        changes.push(change);
        bytes = rest;
    }
    Ok(changes)
}

/// 荷から組み立てた文書の、比べるための要約
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DocumentDigest {
    pub heads: BTreeSet<ChangeHash>,
    /// 前の変更が届いていないので、まだ取り込めない変更
    pub waiting: BTreeSet<ChangeHash>,
}

/// 封をしていない荷を順に足して、文書を組み立てる
#[derive(Default)]
pub struct DocumentBuilder {
    document: Automerge,
    hashes: BTreeSet<ChangeHash>,
}

impl DocumentBuilder {
    pub fn add(&mut self, item: &Item) -> Result<(), SyncError> {
        let ItemBody::Readable(bytes) = &item.body else {
            return Err(SyncError::Malformed("the item is sealed".into()));
        };
        let failed = |error: String| SyncError::Malformed(format!("change: {error}"));
        let mut changes = Vec::new();
        for bytes in decode_changes(bytes)? {
            let change = Change::from_bytes(bytes.to_vec()).map_err(|e| failed(e.to_string()))?;
            self.hashes.insert(change.hash().0);
            changes.push(change);
        }
        self.document
            .apply_changes(changes)
            .map_err(|e| failed(e.to_string()))
    }

    pub fn digest(self) -> DocumentDigest {
        let heads = self.document.get_heads().iter().map(|h| h.0).collect();
        let waiting = self
            .hashes
            .into_iter()
            .filter(|hash| {
                let hash = automerge::ChangeHash(*hash);
                self.document.get_change_by_hash(&hash).is_none()
            })
            .collect();
        DocumentDigest { heads, waiting }
    }
}

#[cfg(test)]
mod tests {
    use automerge::{AutoCommit, ROOT, transaction::Transactable};
    use flequit_infrastructure_automerge::signatures::{SecretKey, SignedDocumentId};

    use super::*;

    const DOC: SignedDocumentId = SignedDocumentId([1; 16]);

    /// 変更を 1 つずつ `count` 個作る
    fn changes(count: i64) -> Vec<(ChangeHash, Vec<u8>)> {
        let mut doc = AutoCommit::new();
        for value in 0..count {
            doc.put(ROOT, "value", value).unwrap();
            doc.commit();
        }
        doc.get_changes(&[])
            .iter()
            .map(|change| (change.hash().0, change.raw_bytes().to_vec()))
            .collect()
    }

    fn record(kind: RecordKind, hashes: Vec<ChangeHash>) -> SignatureRecord {
        SignatureRecord::sign(&SecretKey::generate(), kind, DOC, None, hashes)
    }

    #[test]
    fn changes_round_trip_through_their_encoding() {
        let changes = [b"first".to_vec(), Vec::new(), b"third".to_vec()];
        assert_eq!(decode_changes(&encode_changes(&changes)).unwrap(), changes);
        assert!(decode_changes(&[]).unwrap().is_empty());
    }

    #[test]
    fn cut_short_changes_are_refused() {
        let bytes = encode_changes(&[b"change"]);
        for end in 1..bytes.len() {
            assert!(decode_changes(&bytes[..end]).is_err(), "cut at {end}");
        }
    }

    #[test]
    fn a_readable_item_carries_exactly_the_changes_of_its_record() {
        let made = changes(3);
        let hashes: Vec<_> = made.iter().map(|(hash, _)| *hash).collect();
        let bytes: Vec<_> = made.iter().map(|(_, bytes)| bytes.clone()).collect();
        let record = record(RecordKind::Changes, hashes[..2].to_vec());

        assert!(Item::readable(record.clone(), &bytes[..2]).is_ok());
        for wrong in [&bytes[..1], &bytes[..], &bytes[1..]] {
            assert!(matches!(
                Item::readable(record.clone(), wrong),
                Err(SyncError::ChangesMismatch)
            ));
        }
        assert!(Item::readable(record, &[b"not a change"]).is_err());
    }

    #[test]
    fn a_digest_tells_what_a_document_still_waits_for() {
        let made = changes(3);
        let item = |index: usize| {
            let (hash, bytes) = &made[index];
            Item::readable(record(RecordKind::Changes, vec![*hash]), &[bytes]).unwrap()
        };
        let digest = |indexes: &[usize]| {
            let mut builder = DocumentBuilder::default();
            for index in indexes {
                builder.add(&item(*index)).unwrap();
            }
            builder.digest()
        };
        assert_eq!(digest(&[0, 1, 2]), digest(&[2, 0, 1]));
        assert_eq!(digest(&[0, 1, 2]).heads, BTreeSet::from([made[2].0]));
        let gap = digest(&[0, 2]);
        assert_eq!(gap.heads, BTreeSet::from([made[0].0]));
        assert_eq!(gap.waiting, BTreeSet::from([made[2].0]));
    }

    #[test]
    fn an_adopting_item_carries_changes_its_record_does_not_name() {
        let made = changes(3);
        let bytes: Vec<_> = made.iter().map(|(_, bytes)| bytes.clone()).collect();
        let record = record(RecordKind::Adopt, vec![made[2].0]);
        assert!(Item::readable(record.clone(), &bytes).is_ok());
        assert!(Item::readable(record, &[bytes[0].clone(), bytes[0].clone()]).is_err());
    }
}
