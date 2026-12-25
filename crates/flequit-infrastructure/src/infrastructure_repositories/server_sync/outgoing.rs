//! 手元の署名の記録から、サーバに無い分の荷を作る

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use flequit_infrastructure_automerge::infrastructure::document::Document;
use flequit_infrastructure_automerge::signatures::{
    ChangeHash, KeyList, RecordKind, SignatureLog, SignatureRecord, signatures_dir, valid_prefix,
};
use flequit_sync::Item;
use flequit_sync::api::WireItem;
use flequit_types::errors::repository_error::RepositoryError;

/// 1 度の要求で送る本体の量の目安と、荷の数の上限
const BATCH_BYTES: usize = 4 * 1024 * 1024;
const BATCH_ITEMS: usize = 200;

/// `stored`（鍵 ID ごとの、サーバにある最後の連番）の後に続く荷。鍵ごとに連番の順
pub(super) fn missing_items(
    document: &Document,
    automerge_dir: &Path,
    keys: &KeyList,
    stored: &BTreeMap<String, u64>,
) -> Result<Vec<WireItem>, RepositoryError> {
    let dir = signatures_dir(automerge_dir, &document.doc_type.filename());
    let doc = document.signed_id();
    let mut logs: Vec<Vec<SignatureRecord>> = Vec::new();
    for log in SignatureLog::list(&dir).map_err(failed)? {
        // 知らない鍵の記録と、失効した後の記録は、サーバも受け取らない
        let Some(key) = keys.key(&log.key) else {
            continue;
        };
        let records = log.read().map_err(failed)?;
        let valid = valid_prefix(&records, &key.public_key, doc)
            .iter()
            .take_while(|record| keys.allows(&record.key, doc, record.seq));
        logs.push(valid.cloned().collect());
    }
    // ほかの記録が運ぶ変更は、引き受けの荷に入れない
    let carried: HashSet<ChangeHash> = logs
        .iter()
        .flatten()
        .filter(|record| record.kind == RecordKind::Changes)
        .flat_map(|record| record.hashes.iter().copied())
        .collect();
    let mut items = Vec::new();
    for records in logs {
        for record in records {
            if stored
                .get(&record.key.to_hex())
                .is_some_and(|last| record.seq <= *last)
            {
                continue;
            }
            let hashes = match record.kind {
                RecordKind::Changes => record.hashes.clone(),
                RecordKind::Adopt => adopted(document, &record.hashes, &carried),
            };
            // 隔離していて手元の文書に無い変更。連番は飛ばせないので、この鍵はここまで
            let Some(changes) = document.raw_changes(&hashes) else {
                break;
            };
            items.push(WireItem::new(
                &Item::readable(record, &changes).map_err(failed)?,
            ));
        }
    }
    Ok(items)
}

fn failed<E: std::fmt::Display>(error: E) -> RepositoryError {
    RepositoryError::AutomergeError(error.to_string())
}

/// 引き受けた先頭とその祖先のうち、どの記録にも無いもの
fn adopted(
    document: &Document,
    heads: &[ChangeHash],
    carried: &HashSet<ChangeHash>,
) -> Vec<ChangeHash> {
    let later: HashSet<ChangeHash> = document.changes_after(heads).into_iter().collect();
    document
        .changes_after(&[])
        .into_iter()
        .filter(|hash| !later.contains(hash) && !carried.contains(hash))
        .collect()
}

/// 1 度の要求ごとに分ける。1 つで目安を超える荷は、それだけで送る
pub(super) fn batches(items: Vec<WireItem>) -> Vec<Vec<WireItem>> {
    let mut batches: Vec<Vec<WireItem>> = Vec::new();
    let mut size = 0;
    for item in items {
        let length = item.body.len();
        match batches.last_mut() {
            Some(batch) if batch.len() < BATCH_ITEMS && size + length <= BATCH_BYTES => {
                size += length;
                batch.push(item);
            }
            _ => {
                size = length;
                batches.push(vec![item]);
            }
        }
    }
    batches
}

#[cfg(test)]
mod tests {
    use flequit_sync::ContentMode;

    use super::*;

    fn item(length: usize) -> WireItem {
        WireItem {
            record: serde_json::Value::Null,
            mode: ContentMode::Readable,
            epoch: None,
            body: "x".repeat(length),
        }
    }

    #[test]
    fn requests_stay_small_but_carry_every_item() {
        let sizes = |lengths: &[usize]| -> Vec<usize> {
            batches(lengths.iter().map(|&length| item(length)).collect())
                .iter()
                .map(Vec::len)
                .collect()
        };
        assert_eq!(sizes(&[]), Vec::<usize>::new());
        assert_eq!(sizes(&[1; 450]), [200, 200, 50]);
        assert_eq!(sizes(&[1, BATCH_BYTES * 2, 1, 1]), [1, 1, 2]);
    }
}
