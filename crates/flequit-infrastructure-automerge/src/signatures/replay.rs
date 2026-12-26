//! 履歴をたどって、変更 1 つずつの前後の文書の中身を求める
//!
//! 時点を指定した読み出し（`read_map_at`）は、変更ごとに文書全体を履歴と突き合わせるため、変更が増えると
//! とても遅い（2,000 件で数分）。代わりに変更を順に適用した文書を持ち、変わった所だけを読み直す。

use std::collections::{HashMap, HashSet};

use automerge::patches::{PatchAction, PatchLog};
use automerge::{Automerge, Change, ChangeHash, Prop, ROOT, ReadDoc};
use serde_json::{Map, Value as Json};

use crate::infrastructure::json::read::{read_map, read_value};

/// 持っておく枝の数。端末の数だけ並行に書かれた履歴でも、枝を作り直さずに済むようにする
const MAX_BRANCHES: usize = 8;

/// ある時点の文書
struct Branch {
    doc: Automerge,
    /// 整列済み
    heads: Vec<ChangeHash>,
    /// `doc` の中身
    state: Json,
    /// 1 つ前の `state`。`stale` の所だけが古く、使う前に合わせる
    previous: Json,
    /// `state` と `previous` で違うかもしれない所
    stale: HashSet<Spot>,
}

/// 文書の上から 2 段目までの場所（`tasks` の 1 件など）
type Spot = (String, Option<String>);

/// 履歴をたどる
pub(super) struct Replay<'a> {
    changes: HashMap<ChangeHash, &'a Change>,
    /// 変更の依存先の組ごとの、まだ見ていない変更の数
    waiting: HashMap<Vec<ChangeHash>, usize>,
    /// 使った順。最後が最も新しい
    branches: Vec<Branch>,
}

impl<'a> Replay<'a> {
    /// `changes` は履歴のすべて（依存の順）、`local` はその始めの部分の文書
    pub fn new(changes: &'a [Change], local: &Automerge) -> Self {
        let mut waiting = HashMap::new();
        for change in changes {
            *waiting.entry(sorted(change.deps())).or_default() += 1;
        }
        Self {
            changes: changes
                .iter()
                .map(|change| (change.hash(), change))
                .collect(),
            waiting,
            branches: vec![Branch::new(local.clone())],
        }
    }

    /// `change` の依存先の時点と、`change` を加えた時点の中身。読めなければ `None`
    pub fn step(&mut self, change: &Change) -> Option<(&Json, &Json)> {
        let deps = sorted(change.deps());
        let mut branch = self.take(&deps)?;
        let left = self.waiting.entry(deps).or_default();
        *left = left.saturating_sub(1);
        if *left > 0 {
            // 並行に書かれた別の変更が、同じ時点から始まる
            self.keep(branch.clone());
        }
        branch.apply(vec![change.clone()])?;
        self.keep(branch);
        let branch = self.branches.last()?;
        Some((&branch.previous, &branch.state))
    }

    /// `heads` の時点の中身
    pub fn state_at(&mut self, heads: &[ChangeHash]) -> Option<Json> {
        let mut doc = Automerge::new();
        doc.apply_changes(self.missing(&doc, heads)?).ok()?;
        Some(read_map(&doc, &ROOT))
    }

    /// `heads` の時点の枝を取り出す。無ければ、最も近い枝を進める
    fn take(&mut self, heads: &[ChangeHash]) -> Option<Branch> {
        if let Some(at) = self
            .branches
            .iter()
            .rposition(|branch| branch.heads == heads)
        {
            return Some(self.branches.remove(at));
        }
        let nearest = self
            .branches
            .iter()
            .enumerate()
            .filter_map(|(at, branch)| Some((at, self.missing(&branch.doc, heads)?)))
            .min_by_key(|(_, missing)| missing.len());
        let (mut branch, missing) = match nearest {
            Some((at, missing)) => {
                let is_awaited = self
                    .waiting
                    .get(&self.branches[at].heads)
                    .is_some_and(|left| *left > 0);
                let branch = match is_awaited {
                    true => self.branches[at].clone(),
                    false => self.branches.remove(at),
                };
                (branch, missing)
            }
            None => {
                let empty = Automerge::new();
                let missing = self.missing(&empty, heads)?;
                (Branch::new(empty), missing)
            }
        };
        branch.apply(missing)?;
        Some(branch)
    }

    fn keep(&mut self, branch: Branch) {
        if self.branches.len() >= MAX_BRANCHES {
            self.branches.remove(0);
        }
        self.branches.push(branch);
    }

    /// `doc` を `heads` の時点まで進めるのに足りない変更。`doc` がその時点より先か、別の枝なら `None`
    fn missing(&self, doc: &Automerge, heads: &[ChangeHash]) -> Option<Vec<Change>> {
        let mut ahead: HashSet<ChangeHash> = doc.get_heads().into_iter().collect();
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        let mut open = heads.to_vec();
        while let Some(hash) = open.pop() {
            if !seen.insert(hash) {
                continue;
            }
            if doc.get_change_meta_by_hash(&hash).is_some() {
                ahead.remove(&hash);
                continue;
            }
            let change = *self.changes.get(&hash)?;
            open.extend(change.deps());
            missing.push(change.clone());
        }
        // 足りない変更からたどり着けない先頭があれば、その時点に無い変更を含んでいる
        ahead.is_empty().then_some(missing)
    }
}

impl Clone for Branch {
    fn clone(&self) -> Self {
        Self {
            doc: self.doc.clone(),
            heads: self.heads.clone(),
            state: self.state.clone(),
            previous: self.previous.clone(),
            stale: self.stale.clone(),
        }
    }
}

impl Branch {
    fn new(doc: Automerge) -> Self {
        let state = read_map(&doc, &ROOT);
        Self {
            heads: sorted(&doc.get_heads()),
            previous: state.clone(),
            state,
            doc,
            stale: HashSet::new(),
        }
    }

    fn apply(&mut self, changes: Vec<Change>) -> Option<()> {
        for spot in std::mem::take(&mut self.stale) {
            copy_spot(&self.state, &mut self.previous, &spot);
        }
        let mut log = PatchLog::active();
        self.doc.apply_changes_log_patches(changes, &mut log).ok()?;
        for patch in self.doc.make_patches(&mut log) {
            let action = match patch.action {
                PatchAction::PutMap { key, .. } | PatchAction::DeleteMap { key } => Some(key),
                PatchAction::Increment { prop, .. } | PatchAction::Conflict { prop } => {
                    map_key(&prop)
                }
                _ => None,
            };
            let keys: Vec<String> = patch
                .path
                .iter()
                .map_while(|(_, prop)| map_key(prop))
                .chain(action)
                .take(2)
                .collect();
            let mut keys = keys.into_iter();
            if let Some(first) = keys.next() {
                self.stale.insert((first, keys.next()));
            }
        }
        for spot in &self.stale {
            reread(&self.doc, &mut self.state, spot);
        }
        self.heads = sorted(&self.doc.get_heads());
        Some(())
    }
}

fn map_key(prop: &Prop) -> Option<String> {
    match prop {
        Prop::Map(key) => Some(key.clone()),
        Prop::Seq(_) => None,
    }
}

fn sorted(hashes: &[ChangeHash]) -> Vec<ChangeHash> {
    let mut hashes = hashes.to_vec();
    hashes.sort_unstable();
    hashes
}

/// `state` の `spot` を `doc` から読み直す
fn reread(doc: &Automerge, state: &mut Json, (first, second): &Spot) {
    let Json::Object(root) = state else {
        return;
    };
    let Ok(Some((value, object))) = doc.get(ROOT, first.as_str()) else {
        root.remove(first);
        return;
    };
    // 2 段目だけを読み直せるのは、1 段目が前からオブジェクトのとき。オブジェクトごと置き換わった
    // ときは、1 段目の場所も `stale` に入っている
    if let Some(second) = second
        && let Some(Json::Object(inner)) = root.get_mut(first)
        && value.is_object()
    {
        match doc.get(&object, second.as_str()) {
            Ok(Some((value, object))) => {
                inner.insert(second.clone(), read_value(doc, &value, &object));
            }
            _ => {
                inner.remove(second);
            }
        }
        return;
    }
    root.insert(first.clone(), read_value(doc, &value, &object));
}

fn copy_spot(from: &Json, to: &mut Json, (first, second): &Spot) {
    let Json::Object(to) = to else {
        return;
    };
    match (from.get(first), second) {
        (Some(Json::Object(from)), Some(second)) if to.get(first).is_some_and(Json::is_object) => {
            if let Some(Json::Object(to)) = to.get_mut(first) {
                copy_key(from, to, second);
            }
        }
        (Some(value), _) => {
            to.insert(first.clone(), value.clone());
        }
        (None, _) => {
            to.remove(first);
        }
    }
}

fn copy_key(from: &Map<String, Json>, to: &mut Map<String, Json>, key: &str) {
    match from.get(key) {
        Some(value) => {
            to.insert(key.to_string(), value.clone());
        }
        None => {
            to.remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use automerge::transaction::Transactable;
    use automerge::{ObjType, ScalarValue};

    use super::*;
    use crate::infrastructure::json::read::read_map_at;

    /// 再現できる乱数（xorshift）
    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % limit as u64) as usize
        }
    }

    /// 数か所を書き換えた変更を 1 つ足す
    fn edit(doc: &mut Automerge, random: &mut Random) {
        let mut tx = doc.transaction();
        for _ in 0..=random.below(3) {
            let first = ["tasks", "members", "name"][random.below(3)];
            let second = ["a", "b", "c"][random.below(3)];
            let value = random.below(1_000) as i64;
            let inner = tx.get(ROOT, first).unwrap().filter(|(v, _)| v.is_object());
            match (random.below(10), inner) {
                (0, _) => tx.delete(ROOT, first).unwrap(),
                (1, _) => tx.put(ROOT, first, value).unwrap(),
                (2, _) | (_, None) => {
                    let inner = tx.put_object(ROOT, first, ObjType::Map).unwrap();
                    tx.put(&inner, second, value).unwrap();
                }
                (3, Some((_, inner))) => tx.delete(&inner, second).unwrap(),
                (4, Some((_, inner))) => {
                    tx.put(&inner, second, ScalarValue::counter(value)).unwrap();
                }
                (5, Some((_, inner))) => {
                    // カウンターのときだけ成り立つ
                    let _ = tx.increment(&inner, second, value);
                }
                (_, Some((_, inner))) => {
                    let record = tx.get(&inner, second).unwrap();
                    let record = match record {
                        Some((value, record)) if value.is_object() => record,
                        _ => tx.put_object(&inner, second, ObjType::Map).unwrap(),
                    };
                    tx.put(&record, "title", value).unwrap();
                    let list = tx.put_object(&record, "list", ObjType::List).unwrap();
                    tx.insert(&list, 0, value).unwrap();
                }
            }
        }
        tx.commit();
    }

    #[test]
    fn every_change_shows_what_reading_the_history_shows() {
        for seed in 1..=60 {
            let mut random = Random(seed);
            let mut devices = vec![Automerge::new()];
            edit(&mut devices[0], &mut random);
            for _ in 0..3 {
                let copy = devices[0].fork();
                devices.push(copy);
            }
            let mut local = Automerge::new();
            for step in 0..60 {
                let one = random.below(devices.len());
                if random.below(4) == 0 {
                    let mut other = devices[random.below(4)].clone();
                    devices[one].merge(&mut other).unwrap();
                } else {
                    edit(&mut devices[one], &mut random);
                }
                if step == 20 && seed % 2 == 0 {
                    local = devices[one].clone();
                }
            }
            let mut whole = devices.remove(0);
            for other in &mut devices {
                whole.merge(other).unwrap();
            }

            let changes = whole.get_changes(&[]);
            let mut replay = Replay::new(&changes, &local);
            for change in &changes {
                let (before, after) = replay.step(change).unwrap();
                assert_eq!(*before, read_map_at(&whole, &ROOT, change.deps()));
                assert_eq!(*after, read_map_at(&whole, &ROOT, &[change.hash()]));
            }
            assert_eq!(
                replay.state_at(&whole.get_heads()).unwrap(),
                read_map(&whole, &ROOT)
            );
        }
    }
}
