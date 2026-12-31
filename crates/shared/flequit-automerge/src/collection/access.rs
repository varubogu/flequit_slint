//! 集合の読み書き

use automerge::transaction::{Transactable, Transaction};
use automerge::{ObjId, ObjType, ROOT, ReadDoc, Value};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use super::{Collection, legacy};
use crate::ContentError;
use crate::json::read::read_value;
use crate::json::reconcile::{reconcile_map, reconcile_prop};

/// 文書の中の集合の全エンティティを返す。集合が無ければ空
pub fn read_collection<T: DeserializeOwned>(
    doc: &impl ReadDoc,
    collection: &Collection<T>,
) -> Result<Vec<T>, ContentError> {
    let Some((value, obj)) = doc.get(ROOT, collection.name())? else {
        return Ok(Vec::new());
    };
    let entries: Vec<Json> = match read_value(doc, &value, &obj) {
        Json::Object(entries) => entries.into_iter().map(|(_, entry)| entry).collect(),
        Json::Array(items) => items,
        _ => Vec::new(),
    };
    entries
        .into_iter()
        // 以前の実装が削除の代わりに null を置いていた所は、無いものとして扱う
        .filter(|entry| !entry.is_null())
        .map(|entry| Ok(serde_json::from_value(entry)?))
        .collect()
}

/// `key` のエンティティを返す
pub fn read_entry<T: DeserializeOwned>(
    doc: &impl ReadDoc,
    collection: &Collection<T>,
    key: &str,
) -> Result<Option<T>, ContentError> {
    match doc.get(ROOT, collection.name())? {
        Some((Value::Object(ObjType::Map), map)) => {
            let entry = match doc.get(&map, key)? {
                Some((value, obj)) => read_value(doc, &value, &obj),
                None => Json::Null,
            };
            if entry.is_null() {
                return Ok(None);
            }
            Ok(Some(serde_json::from_value(entry)?))
        }
        Some((Value::Object(ObjType::List), list)) => legacy::find(doc, &list, collection, key),
        _ => Ok(None),
    }
}

/// `entries`（キー → エンティティ）を書く。既にあるものは、変わったフィールドだけを書き換える
pub fn put_entries<T: DeserializeOwned>(
    tx: &mut Transaction,
    collection: &Collection<T>,
    entries: &serde_json::Map<String, Json>,
) -> Result<(), ContentError> {
    let map = collection_map(tx, collection)?;
    for (key, entry) in entries {
        reconcile_prop(tx, &map, key, entry)?;
    }
    Ok(())
}

/// `keys` のエンティティを消す。消した件数を返す
pub fn delete_entries<T: DeserializeOwned>(
    tx: &mut Transaction,
    collection: &Collection<T>,
    keys: &[String],
) -> Result<usize, ContentError> {
    let Some(map) = existing_collection_map(tx, collection)? else {
        return Ok(0);
    };
    let mut deleted = 0;
    for key in keys {
        if tx.get(&map, key.as_str())?.is_some() {
            tx.delete(&map, key.as_str())?;
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// `remove` が真を返すエンティティを消す。消した件数を返す
pub fn delete_entries_where<T: DeserializeOwned>(
    tx: &mut Transaction,
    collection: &Collection<T>,
    remove: impl Fn(&T) -> bool,
) -> Result<usize, ContentError> {
    let Some(map) = existing_collection_map(tx, collection)? else {
        return Ok(0);
    };
    let keys: Vec<String> = tx.keys(&map).collect();
    let mut deleted = 0;
    for key in keys {
        let entry = match tx.get(&map, key.as_str())? {
            Some((value, obj)) => read_value(tx, &value, &obj),
            None => continue,
        };
        let matched = !entry.is_null() && remove(&serde_json::from_value(entry)?);
        if matched {
            tx.delete(&map, key.as_str())?;
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// 集合を `entries`（キー → エンティティ）にする。変わったエンティティは差分だけを書き、無いものは消す
pub fn replace_entries<T: DeserializeOwned>(
    tx: &mut Transaction,
    collection: &Collection<T>,
    entries: &serde_json::Map<String, Json>,
) -> Result<(), ContentError> {
    let map = collection_map(tx, collection)?;
    reconcile_map(tx, &map, entries)?;
    Ok(())
}

/// エンティティを、[`put_entries`] と [`replace_entries`] に渡す形にする
pub fn to_entries<T: Serialize>(
    collection: &Collection<T>,
    entities: &[T],
) -> Result<serde_json::Map<String, Json>, ContentError> {
    entities
        .iter()
        .map(|entity| Ok((collection.key_of(entity), serde_json::to_value(entity)?)))
        .collect()
}

/// 集合の Map を返す。無ければ作る
fn collection_map<T: DeserializeOwned>(
    tx: &mut Transaction,
    collection: &Collection<T>,
) -> Result<ObjId, ContentError> {
    match existing_collection_map(tx, collection)? {
        Some(map) => Ok(map),
        None => Ok(tx.put_object(ROOT, collection.name(), ObjType::Map)?),
    }
}

/// 集合の Map を返す。無ければ `None`。以前のリスト形式なら Map に変換する
fn existing_collection_map<T: DeserializeOwned>(
    tx: &mut Transaction,
    collection: &Collection<T>,
) -> Result<Option<ObjId>, ContentError> {
    let list = match tx.get(ROOT, collection.name())? {
        Some((Value::Object(ObjType::Map), map)) => return Ok(Some(map)),
        Some((Value::Object(ObjType::List), list)) => list,
        _ => return Ok(None),
    };
    legacy::convert_to_map(tx, &list, collection).map(Some)
}
