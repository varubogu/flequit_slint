//! まだサーバに届いていない変更

use std::collections::VecDeque;
use std::sync::Arc;

use flequit_web_api::{DocumentId, DocumentVersion, DocumentWrite, Edits, WriteRequest};
use uuid::Uuid;

/// 1 つの操作での変更。文書ごとに 1 つ
type Batch = Vec<(DocumentId, Edits)>;

/// 変更を、操作の順に持つ
///
/// 操作の区切りは [`Self::close`] で決まる。閉じるまでの変更は 1 つの要求になる。
#[derive(Debug, Default)]
pub(crate) struct Outbox {
    open: Batch,
    closed: VecDeque<Batch>,
    /// 送ったが、結果が分からない要求。応答が無ければ、同じものを送り直す
    sent: Option<Arc<WriteRequest>>,
}

fn id_of(edits: &Edits, me: DocumentId) -> DocumentId {
    match edits {
        Edits::Project { project_id, .. } => DocumentId::Project(*project_id),
        Edits::Profile { user } => DocumentId::Profile(user.id),
        Edits::Preferences { .. } => me,
    }
}

impl Outbox {
    pub fn is_empty(&self) -> bool {
        self.open.is_empty() && self.closed.is_empty() && self.sent.is_none()
    }

    /// 開いている操作に足す。`preferences` は自分の個人設定
    pub fn add(&mut self, edits: Edits, preferences: DocumentId) {
        let id = id_of(&edits, preferences);
        let existing = self.open.iter_mut().find(|(other, _)| *other == id);
        match (existing, edits) {
            (Some((_, Edits::Project { edits, .. })), Edits::Project { edits: more, .. }) => {
                edits.extend(more)
            }
            (Some((_, Edits::Preferences { edits })), Edits::Preferences { edits: more }) => {
                edits.extend(more);
            }
            (Some((_, existing)), edits) => *existing = edits,
            (None, edits) => self.open.push((id, edits)),
        }
    }

    /// 操作の終わり
    pub fn close(&mut self) {
        if !self.open.is_empty() {
            self.closed.push_back(std::mem::take(&mut self.open));
        }
    }

    /// 次に送る要求。結果が分かるまで同じものを返す。`version` は、いま見ている版
    pub fn next(
        &mut self,
        version: impl Fn(&DocumentId) -> DocumentVersion,
    ) -> Option<Arc<WriteRequest>> {
        if self.sent.is_none() {
            self.close();
            let writes = self
                .closed
                .pop_front()?
                .into_iter()
                .map(|(id, edits)| DocumentWrite {
                    base: version(&id),
                    edits,
                })
                .collect();
            self.sent = Some(Arc::new(WriteRequest {
                id: Uuid::new_v4(),
                writes,
            }));
        }
        self.sent.clone()
    }

    /// 送った要求の結果が分かった
    pub fn settle(&mut self) {
        self.sent = None;
    }

    /// 送った要求が断られた。続きの変更のうち、同じ文書を元にするものも捨て、捨てた文書を返す
    pub fn refuse(&mut self, preferences: DocumentId) -> Vec<DocumentId> {
        let mut lost: Vec<DocumentId> = self
            .sent
            .take()
            .iter()
            .flat_map(|request| &request.writes)
            .map(|write| id_of(&write.edits, preferences))
            .collect();
        self.close();
        self.closed.retain(|batch| {
            let is_kept = batch.iter().all(|(id, _)| !lost.contains(id));
            if !is_kept {
                lost.extend(batch.iter().map(|(id, _)| *id));
            }
            is_kept
        });
        lost
    }

    /// `id` に、まだ届いていない変更があるか
    pub fn touches(&self, id: DocumentId, preferences: DocumentId) -> bool {
        let waiting = self.closed.iter().chain([&self.open]).flatten();
        let sent = self.sent.iter().flat_map(|request| &request.writes);
        waiting.map(|(other, _)| *other).any(|other| other == id)
            || sent
                .map(|write| id_of(&write.edits, preferences))
                .any(|other| other == id)
    }
}
