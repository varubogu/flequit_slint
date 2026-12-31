//! 他の端末から届いた文書の変更を、署名で確かめてから取り込む
//!
//! `change-signatures.md`「取り込むとき」の手順を行う。記録の鎖・署名・鍵の一覧（1〜3）はここで確かめ、
//! 変更の作成者と役割（4）は呼び出し側が `accept` で判断する（変更の中身とプロジェクトのメンバーを
//! 知っているのは呼び出し側のため）。どれかを満たさない変更と、それに依存する変更は取り込まずに隔離する（5）。
//!
//! 判定は [`verify_incoming`] にあり、ファイルに触れない。端末は届いた文書を取り込むときに、
//! 同期サーバは荷から文書を組み立てるときに使う。

use std::collections::HashSet;

use automerge::{Automerge, Change};
use serde_json::Value as Json;

use super::record::ChangeHash;
use super::replay::Replay;
use super::verify::{Authentication, ChangeClaim};
use crate::json::read::read_map;

/// 届いた変更 1 つと、それについて署名から言えること
#[derive(Clone, Debug)]
pub struct IncomingChange<'a> {
    pub hash: ChangeHash,
    /// この変更を書いたと署名で名乗っている②
    pub claims: Vec<ChangeClaim>,
    /// この変更を（署名の導入前の変更として）引き受けた②。所有者のものかは `accept` で確かめる
    pub adopted_by: Vec<ChangeClaim>,
    /// 引き受けた時点（引き受けた先頭）の文書の中身。`adopted_by` と同じ順
    pub adopted_states: Vec<&'a Json>,
    /// 依存先（deps）の時点の文書の中身
    pub before: &'a Json,
    /// 依存先にこの変更を加えた時点の文書の中身
    pub after: &'a Json,
    /// 取り込む前の、手元の文書の中身（隔離した変更を、承認などの後に確かめ直すため）
    pub current: &'a Json,
}

/// 取り込まなかった変更
#[derive(Clone, Debug)]
pub struct QuarantinedChange {
    pub hash: ChangeHash,
    pub reason: QuarantineReason,
    /// 変更の生のバイト列（確かめ直すために残す）
    pub bytes: Vec<u8>,
}

/// 取り込まなかった理由
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QuarantineReason {
    /// 有効な署名も引き受けも無い
    Unsigned,
    /// 署名はあるが、`accept` が認めなかった（作成者や役割が合わない）
    Rejected,
    /// 依存する変更が取り込めない
    MissingDependency,
}

/// 取り込みの結果
#[derive(Clone, Debug, Default)]
pub struct ImportReport {
    pub applied: Vec<ChangeHash>,
    pub quarantined: Vec<QuarantinedChange>,
}

/// `incoming` にあって `local` に無い変更のうち、確かめられたものを依存の順に返す
///
/// `incoming` は `local` の変更をすべて含んでいること。何も書き換えないので、返した変更は呼び出し側で足す。
pub fn verify_incoming(
    local: &Automerge,
    incoming: &Automerge,
    authentication: &Authentication,
    accept: impl Fn(&IncomingChange<'_>) -> bool,
) -> (ImportReport, Vec<Change>) {
    let changes = incoming.get_changes(&[]);
    let known: HashSet<ChangeHash> = local
        .get_changes_meta(&[])
        .into_iter()
        .map(|change| change.hash.0)
        .collect();
    let mut replay = Replay::new(&changes, local);

    // 引き受けた先頭とその祖先（自分を含む）
    let mut adopted: Vec<(HashSet<ChangeHash>, ChangeClaim, Json)> = Vec::new();
    for (heads, claim) in &authentication.adopted {
        let heads: Vec<automerge::ChangeHash> = heads
            .iter()
            .map(|hash| automerge::ChangeHash(*hash))
            .collect();
        let Some(state) = replay.state_at(&heads) else {
            // 引き受けた先の変更が、まだ届いていない
            continue;
        };
        let after: HashSet<ChangeHash> = incoming
            .get_changes_meta(&heads)
            .into_iter()
            .map(|change| change.hash.0)
            .collect();
        let ancestors = changes
            .iter()
            .map(|change| change.hash().0)
            .filter(|hash| !after.contains(hash))
            .collect();
        adopted.push((ancestors, *claim, state));
    }

    let mut report = ImportReport::default();
    let mut accepted: HashSet<ChangeHash> = HashSet::new();
    let mut to_apply = Vec::new();
    let current = read_map(local, &automerge::ROOT);
    for change in &changes {
        let hash = change.hash().0;
        if known.contains(&hash) {
            continue;
        }
        let deps_ok = change
            .deps()
            .iter()
            .all(|dep| accepted.contains(&dep.0) || known.contains(&dep.0));
        let claims = authentication
            .claims
            .get(&hash)
            .cloned()
            .unwrap_or_default();
        let (adopted_by, adopted_states): (Vec<ChangeClaim>, Vec<&Json>) = adopted
            .iter()
            .filter(|(ancestors, _, _)| ancestors.contains(&hash))
            .map(|(_, claim, state)| (*claim, state))
            .unzip();
        let reason = if !deps_ok {
            Some(QuarantineReason::MissingDependency)
        } else if claims.is_empty() && adopted_by.is_empty() {
            Some(QuarantineReason::Unsigned)
        } else {
            let is_accepted = replay.step(change).is_some_and(|(before, after)| {
                accept(&IncomingChange {
                    hash,
                    claims,
                    adopted_by,
                    adopted_states,
                    before,
                    after,
                    current: &current,
                })
            });
            (!is_accepted).then_some(QuarantineReason::Rejected)
        };
        match reason {
            Some(reason) => report.quarantined.push(QuarantinedChange {
                hash,
                reason,
                bytes: change.raw_bytes().to_vec(),
            }),
            None => {
                accepted.insert(hash);
                report.applied.push(hash);
                to_apply.push(change.clone());
            }
        }
    }
    (report, to_apply)
}
