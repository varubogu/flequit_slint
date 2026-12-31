//! Automerge の値を JSON として読む

use automerge::{ChangeHash, ObjId, ObjType, Prop, ReadDoc, ScalarValue, Value};
use serde_json::Value as Json;

/// これより深い入れ子は読まずに null とする。届いた文書がどれだけ深くても、スタックを使い切らないようにする
/// （アプリが書くのは 10 段まで）
const MAX_DEPTH: usize = 100;

/// `value`（`obj` はそのオブジェクト ID）を JSON に変換する
pub fn read_value<D: ReadDoc>(doc: &D, value: &Value, obj: &ObjId) -> Json {
    Reader { doc, heads: None }.value(value, obj, 0)
}

/// Map オブジェクトを JSON のオブジェクトとして読む
pub fn read_map<D: ReadDoc>(doc: &D, obj: &ObjId) -> Json {
    Reader { doc, heads: None }.map(obj, 0)
}

/// List オブジェクトの要素を読む
pub fn read_list<D: ReadDoc>(doc: &D, obj: &ObjId) -> Vec<Json> {
    Reader { doc, heads: None }.list(obj, 0)
}

/// `heads` の時点の Map オブジェクトを JSON として読む（[`read_map`] の時点指定版）
///
/// `fork_at` を使わない。automerge 0.7 の `fork_at` は、1 つの変更で複数の値を書いた文書で
/// 落ちることがあるため
pub fn read_map_at<D: ReadDoc>(doc: &D, obj: &ObjId, heads: &[ChangeHash]) -> Json {
    let heads = Some(heads);
    Reader { doc, heads }.map(obj, 0)
}

struct Reader<'a, D> {
    doc: &'a D,
    /// この時点を読む。`None` なら今
    heads: Option<&'a [ChangeHash]>,
}

impl<D: ReadDoc> Reader<'_, D> {
    fn value(&self, value: &Value, obj: &ObjId, depth: usize) -> Json {
        match value {
            Value::Scalar(scalar) => scalar_to_json(scalar),
            Value::Object(_) if depth >= MAX_DEPTH => Json::Null,
            Value::Object(ObjType::Map | ObjType::Table) => self.map(obj, depth),
            Value::Object(ObjType::List) => Json::Array(self.list(obj, depth)),
            Value::Object(ObjType::Text) => Json::String(
                match self.heads {
                    Some(heads) => self.doc.text_at(obj, heads),
                    None => self.doc.text(obj),
                }
                .unwrap_or_default(),
            ),
        }
    }

    fn map(&self, obj: &ObjId, depth: usize) -> Json {
        let keys = match self.heads {
            Some(heads) => self.doc.keys_at(obj, heads),
            None => self.doc.keys(obj),
        };
        let mut map = serde_json::Map::new();
        for key in keys {
            if let Some((value, nested)) = self.get(obj, key.as_str()) {
                map.insert(key, self.value(&value, &nested, depth + 1));
            }
        }
        Json::Object(map)
    }

    fn list(&self, obj: &ObjId, depth: usize) -> Vec<Json> {
        let length = match self.heads {
            Some(heads) => self.doc.length_at(obj, heads),
            None => self.doc.length(obj),
        };
        (0..length)
            .filter_map(|index| {
                let (value, nested) = self.get(obj, index)?;
                Some(self.value(&value, &nested, depth + 1))
            })
            .collect()
    }

    fn get(&self, obj: &ObjId, prop: impl Into<Prop>) -> Option<(Value<'_>, ObjId)> {
        match self.heads {
            Some(heads) => self.doc.get_at(obj, prop, heads),
            None => self.doc.get(obj, prop),
        }
        .ok()
        .flatten()
    }
}

/// スカラー値を JSON に変換する
pub fn scalar_to_json(value: &ScalarValue) -> Json {
    match value {
        ScalarValue::Null => Json::Null,
        ScalarValue::Boolean(b) => Json::Bool(*b),
        ScalarValue::Int(i) => Json::Number((*i).into()),
        ScalarValue::F64(f) => Json::Number(
            serde_json::Number::from_f64(*f).unwrap_or_else(|| serde_json::Number::from(0)),
        ),
        ScalarValue::Str(s) => Json::String(s.to_string()),
        // バイト列は文字列として表現
        ScalarValue::Bytes(b) => Json::String(format!("bytes[{}]", b.len())),
        ScalarValue::Timestamp(ts) => Json::Number((*ts).into()),
        // Counterの値は直接取得できないため0とする
        ScalarValue::Counter(_) => Json::Number(0.into()),
        ScalarValue::Uint(u) => Json::Number((*u).into()),
        // 未知の型はNullとする
        ScalarValue::Unknown { .. } => Json::Null,
    }
}

#[cfg(test)]
mod tests {
    use automerge::transaction::Transactable;
    use automerge::{Automerge, ROOT};

    use super::*;

    #[test]
    fn a_document_nested_without_end_is_read_down_to_a_limit() {
        let mut doc = Automerge::new();
        let mut tx = doc.transaction();
        let mut parent = ROOT;
        for _ in 0..2_000 {
            parent = tx.put_object(&parent, "in", ObjType::Map).unwrap();
        }
        tx.commit();
        let mut json = &read_map(&doc, &ROOT);
        let mut depth = 0;
        while let Some(inner) = json.get("in") {
            json = inner;
            depth += 1;
        }
        assert_eq!(depth, MAX_DEPTH);
        assert!(json.is_null());
    }
}
