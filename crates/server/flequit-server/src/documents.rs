//! 荷から組み立てた文書
//!
//! 封をしていない置き場の文書を、端末と同じ判定（[`verify_incoming`]）で組み立ててメモリに持つ。次からは続きの荷だけを
//! 取り込む。見せてよい相手かは、使う側が要求ごとに確かめる。
//!
//! 設計: `docs/ja/develop/design/data/calendar-delivery.md`「サーバでの文書の組み立て」

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use automerge::{Automerge, Change, ChangeHash, ObjType, ReadDoc, Value};
use flequit_infrastructure_automerge::errors::automerge_error::AutomergeError;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::infrastructure::draft::{Draft, write_at};
use flequit_infrastructure_automerge::infrastructure::json::read::read_map;
use flequit_infrastructure_automerge::infrastructure::server_spaces::{
    JoinStage, ServerSpace, server_spaces_in,
};
use flequit_infrastructure_automerge::infrastructure::signing_roots::signing_roots_in;
use flequit_infrastructure_automerge::infrastructure::task_projects::contents::ProjectContents;
use flequit_infrastructure_automerge::signatures::{
    Authentication, ChangeClaim, KeyId, KeyList, KeyRole, Membership, RecordKind, SignatureRecord,
    SignedDocumentId, authenticate, document_rules, verify_incoming,
};
use flequit_model::models::task_projects::project::ProjectTree;
use flequit_model::models::task_projects::task::Task;
use flequit_model::types::id_types::{ProjectId, TaskId, UserId};
use flequit_query::tasks::TagNames;
use flequit_query::tree::{assemble, to_tree};
use flequit_sync::{ContentMode, DocumentKind, Item, ItemBody, Principal, SpaceId, decode_changes};
use thiserror::Error;
use tokio::sync::{OwnedMutexGuard, Semaphore};

use crate::store::{AssembledCopy, PageLimit, SpaceVersion, Store, StoreError, VisibleSpace};

/// 同時に組み立てる文書の数。同期の要求のために、残りの CPU を空けておく
const CONCURRENT_BUILDS: usize = 2;

/// メモリに持つ量の目安の上限
const MEMORY_LIMIT: usize = 256 * 1024 * 1024;

/// 文書 1 つの上限。これより大きいものは組み立てない
const DOCUMENT_LIMIT: usize = MEMORY_LIMIT / 2;

/// 変更のバイト数から見積もる、メモリでの大きさの倍率
const MEMORY_FACTOR: usize = 4;

/// 取っておいた写しから、これだけ変更が増えたら写しを作り直す
const CHANGES_PER_COPY: usize = 500;

/// これより深いタスクの木は扱わない。作りの悪い文書で、スタックを使い切らないようにする
const MAX_TASK_DEPTH: usize = 200;

#[derive(Debug, Error)]
pub enum DocumentError {
    /// 時間内に組み立て終わらなかった。裏で続いている
    #[error("the document is still being put together")]
    NotReady,
    #[error("the server cannot read the space")]
    Sealed,
    #[error("the document cannot be read: {0}")]
    Unreadable(String),
    /// 変更の元にした版が、文書に無い
    #[error("the document has no such version")]
    UnknownVersion,
    /// その版には書けない変更
    #[error("the change does not fit the document: {0}")]
    Unfit(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

fn unreadable(error: impl ToString) -> DocumentError {
    DocumentError::Unreadable(error.to_string())
}

/// 文書のうち、サーバが使う所
#[derive(Debug, Default)]
pub struct Contents {
    /// 文書の先頭
    pub version: Vec<ChangeHash>,
    /// 所有者が文書に書いた、メンバーの起点
    pub roots: Vec<Principal>,
    /// 今の所有者とメンバー。退出した人や外された人は除く
    pub people: Vec<UserId>,
    /// 所有者が今のメンバーになってからの履歴を、引き受けている鍵。共有したことが無ければ `None`
    pub adopted_by: Option<HashSet<KeyId>>,
    /// 端末が読み込んだときと同じ形。プロジェクトの文書で、基本情報が届いていれば
    pub project: Option<ProjectTree>,
    pub tag_names: TagNames,
    /// 個人設定の文書にある、参加を頼んだ置き場
    pub asked: Vec<ServerSpace>,
}

/// 組み立てた文書の置き場所。使わないものから捨てる
#[derive(Clone)]
pub struct Documents(Arc<Shared>);

struct Shared {
    store: Store,
    builds: Arc<Semaphore>,
    entries: Mutex<HashMap<SpaceId, Entry>>,
}

/// 使っている間、ほかの人が同じ文書を組み立てるのを待たせる
type Slot = OwnedMutexGuard<Option<Assembled>>;

struct Entry {
    slot: Arc<tokio::sync::Mutex<Option<Assembled>>>,
    size: usize,
    used_at: Instant,
}

impl Documents {
    pub fn new(store: Store) -> Self {
        Self(Arc::new(Shared {
            store,
            builds: Arc::new(Semaphore::new(CONCURRENT_BUILDS)),
            entries: Mutex::default(),
        }))
    }

    /// 置き場の今の中身。`patience` の間に組み立て終わらなければ [`DocumentError::NotReady`]
    pub async fn contents(
        &self,
        space: SpaceId,
        patience: Duration,
    ) -> Result<Arc<Contents>, DocumentError> {
        self.visit(space, patience, |assembled| {
            Ok(Arc::clone(&assembled.contents))
        })
        .await
    }

    /// 置き場の今の文書を `read` で読む
    pub async fn read<T: Send + 'static>(
        &self,
        space: SpaceId,
        patience: Duration,
        read: impl FnOnce(&Automerge) -> Result<T, AutomergeError> + Send + 'static,
    ) -> Result<T, DocumentError> {
        self.visit(space, patience, |assembled| {
            read(&assembled.document).map_err(unreadable)
        })
        .await
    }

    /// `base` の版から枝分かれした、`user` の変更を作る。荷にはまだしない。何も変わらなければ `None`
    ///
    /// 端末が取り込むときと同じ決まりで、`user` に書けない変更なら [`StoreError::NotAWriter`]。
    pub async fn draft<T: Send + 'static>(
        &self,
        space: SpaceId,
        doc_type: DocumentType,
        base: Vec<ChangeHash>,
        user: UserId,
        patience: Duration,
        write: impl FnOnce(&mut Draft<'_>) -> Result<T, AutomergeError> + Send + 'static,
    ) -> Result<(Option<Change>, T), DocumentError> {
        self.visit(space, patience, move |assembled| {
            let document = &assembled.document;
            // 空の版が指すのは、まだ何も書かれていない文書だけ（作ったばかりの個人設定など）
            if base.is_empty() != document.get_heads().is_empty()
                || base
                    .iter()
                    .any(|hash| document.get_change_meta_by_hash(hash).is_none())
            {
                return Err(DocumentError::UnknownVersion);
            }
            draft_in(document, &base, user, &doc_type, write)
        })
        .await
    }

    /// まだ置き場の無い文書の、最初の変更を作る
    pub async fn draft_new<T: Send + 'static>(
        &self,
        doc_type: DocumentType,
        user: UserId,
        write: impl FnOnce(&mut Draft<'_>) -> Result<T, AutomergeError> + Send + 'static,
    ) -> Result<(Option<Change>, T), DocumentError> {
        tokio::task::spawn_blocking(move || {
            draft_in(&Automerge::new(), &[], user, &doc_type, write)
        })
        .await
        .map_err(unreadable)?
    }

    async fn visit<T: Send + 'static>(
        &self,
        space: SpaceId,
        patience: Duration,
        look: impl FnOnce(&Assembled) -> Result<T, DocumentError> + Send + 'static,
    ) -> Result<T, DocumentError> {
        let slot = {
            let mut entries = self.entries();
            let entry = entries.entry(space).or_insert_with(|| Entry {
                slot: Arc::default(),
                size: 0,
                used_at: Instant::now(),
            });
            entry.used_at = Instant::now();
            Arc::clone(&entry.slot)
        };
        let documents = self.clone();
        // 待つのをやめても、組み立ては最後まで続ける
        let update = tokio::spawn(async move {
            let slot = slot.lock_owned().await;
            let slot = documents.update(space, slot).await?;
            tokio::task::spawn_blocking(move || match &*slot {
                Some(assembled) => look(assembled),
                None => Err(DocumentError::NotReady),
            })
            .await
            .map_err(unreadable)?
        });
        match tokio::time::timeout(patience, update).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => Err(unreadable(error)),
            Err(_) => Err(DocumentError::NotReady),
        }
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<SpaceId, Entry>> {
        self.0
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    async fn update(&self, space: SpaceId, mut slot: Slot) -> Result<Slot, DocumentError> {
        let version = self.0.store.space_version(space).await?;
        if version.mode != ContentMode::Readable {
            *slot = None;
            self.resize(space, 0);
            return Err(DocumentError::Sealed);
        }
        if let Some(assembled) = &*slot
            && assembled.is_current(&version)
        {
            return Ok(slot);
        }
        // 途中で失敗したら、次は初めから
        let assembled = slot.take();
        self.resize(space, 0);
        let _permit = self.0.builds.acquire().await.map_err(unreadable)?;
        let assembled = self.advance(&version, assembled).await?;
        self.resize(space, assembled.size);
        *slot = Some(assembled);
        Ok(slot)
    }

    /// `version` まで取り込む
    async fn advance(
        &self,
        version: &SpaceVersion,
        assembled: Option<Assembled>,
    ) -> Result<Assembled, DocumentError> {
        let store = &self.0.store;
        let mut assembled = match assembled {
            Some(assembled) => assembled,
            None => self.load_copy(version).await?.unwrap_or_default(),
        };
        while assembled.seq < version.last_seq {
            let page = store
                .readable_items(version.space, assembled.seq, PageLimit::default())
                .await?;
            for stored in page.items {
                assembled.add(version.doc, stored.item)?;
                assembled.seq = stored.seq;
            }
            if !page.has_more {
                break;
            }
        }
        let mut keys = store.key_lists_of(version.space).await?;
        loop {
            let kind = version.kind;
            let doc = version.doc;
            (assembled, keys) = tokio::task::spawn_blocking(move || {
                assembled
                    .settle(kind, doc, &keys)
                    .map(|()| (assembled, keys))
            })
            .await
            .map_err(unreadable)??;
            // 所有者が文書に書いたメンバーの起点。サーバに載る前に外れた人の変更も確かめられる
            let mut has_new = false;
            for person in roots_of(&assembled.document)? {
                if keys.iter().all(|list| list.user != person.user) {
                    keys.push(store.key_list_of(&person).await?);
                    has_new = true;
                }
            }
            if assembled.held.is_empty() || !has_new {
                break;
            }
        }
        let kind = version.kind;
        assembled.access_seq = version.access_seq;
        let (assembled, copy) = tokio::task::spawn_blocking(move || {
            assembled.read(kind)?;
            let copy = assembled.copy_if_due();
            Ok::<_, DocumentError>((assembled, copy))
        })
        .await
        .map_err(unreadable)??;
        if let Some(copy) = copy {
            store.keep_assembled(version.space, &copy).await?;
        }
        Ok(assembled)
    }

    async fn load_copy(&self, version: &SpaceVersion) -> Result<Option<Assembled>, DocumentError> {
        let store = &self.0.store;
        let copy = match store.assembled_copy(version.space).await {
            Ok(Some(copy)) if copy.seq <= version.last_seq => copy,
            Ok(_) => return Ok(None),
            Err(error) => {
                // 荷から作り直せる
                tracing::warn!(%error, space = %version.space.0, "cannot use an assembled document");
                return Ok(None);
            }
        };
        let records = store.records_until(version.space, copy.seq).await?;
        tokio::task::spawn_blocking(move || Assembled::from_copy(copy, records))
            .await
            .map_err(unreadable)?
            .map(Some)
    }

    /// 大きさを書き、上限を超えていれば、使っていないものから捨てる
    fn resize(&self, space: SpaceId, size: usize) {
        let mut entries = self.entries();
        if let Some(entry) = entries.get_mut(&space) {
            entry.size = size;
        }
        let mut total: usize = entries.values().map(|entry| entry.size).sum();
        while total > MEMORY_LIMIT {
            let oldest = entries
                .iter()
                .filter(|(id, entry)| **id != space && entry.size > 0)
                .min_by_key(|(_, entry)| entry.used_at)
                .map(|(id, _)| *id);
            let Some(entry) = oldest.and_then(|id| entries.remove(&id)) else {
                break;
            };
            total -= entry.size;
        }
    }
}

/// 組み立てている文書 1 つ
#[derive(Default)]
struct Assembled {
    /// 確かめられた変更だけの文書
    document: Automerge,
    records: BTreeMap<KeyId, Vec<SignatureRecord>>,
    /// まだ確かめられない変更。依存する変更や、書いた人の承認が後から届くと入る
    held: Vec<Change>,
    seq: u64,
    access_seq: u64,
    size: usize,
    /// 写しを取った後に増えた変更
    changes_since_copy: usize,
    contents: Arc<Contents>,
}

impl Assembled {
    fn from_copy(
        copy: AssembledCopy,
        records: Vec<SignatureRecord>,
    ) -> Result<Self, DocumentError> {
        let mut assembled = Self {
            document: Automerge::load(&copy.document).map_err(unreadable)?,
            seq: copy.seq,
            size: copy.document.len() * MEMORY_FACTOR,
            ..Self::default()
        };
        for record in records {
            assembled.note(record);
        }
        for bytes in copy.held {
            assembled.size += bytes.len() * MEMORY_FACTOR;
            assembled
                .held
                .push(Change::from_bytes(bytes).map_err(unreadable)?);
        }
        Ok(assembled)
    }

    fn is_current(&self, version: &SpaceVersion) -> bool {
        self.seq == version.last_seq
            && (self.held.is_empty() || self.access_seq == version.access_seq)
    }

    fn note(&mut self, record: SignatureRecord) {
        self.size += record.hashes.len() * size_of::<[u8; 32]>() + size_of::<SignatureRecord>();
        self.records.entry(record.key).or_default().push(record);
    }

    /// 荷を足す。中身は [`Self::settle`] で確かめる
    fn add(&mut self, doc: SignedDocumentId, item: Item) -> Result<(), DocumentError> {
        let ItemBody::Readable(bytes) = &item.body else {
            return Err(DocumentError::Sealed);
        };
        if item.record.doc != doc {
            return Err(unreadable("an item is for another document"));
        }
        self.size += bytes.len() * MEMORY_FACTOR;
        if self.size > DOCUMENT_LIMIT {
            return Err(unreadable("the document is too large"));
        }
        for bytes in decode_changes(bytes).map_err(unreadable)? {
            self.held
                .push(Change::from_bytes(bytes.to_vec()).map_err(unreadable)?);
            self.changes_since_copy += 1;
        }
        self.note(item.record);
        Ok(())
    }

    /// 待っている変更のうち、確かめられるものを取り込む
    fn settle(
        &mut self,
        kind: DocumentKind,
        doc: SignedDocumentId,
        keys: &[KeyList],
    ) -> Result<(), DocumentError> {
        if self.held.is_empty() {
            return Ok(());
        }
        let logs: Vec<(KeyId, Vec<SignatureRecord>)> = self
            .records
            .iter()
            .map(|(key, records)| (*key, records.clone()))
            .collect();
        let authentication = authenticate(doc, &logs, keys);
        let mut incoming = self.document.clone();
        incoming
            .apply_changes(self.held.iter().cloned())
            .map_err(unreadable)?;
        let Some(doc_type) = document_type(kind, doc, &incoming, keys) else {
            return Err(unreadable("the content is of another document"));
        };
        loop {
            let (_, accepted) = verify_incoming(
                &self.document,
                &incoming,
                &authentication,
                document_rules(&doc_type),
            );
            if accepted.is_empty() {
                break;
            }
            self.document.apply_changes(accepted).map_err(unreadable)?;
            let document = &self.document;
            self.held
                .retain(|change| document.get_change_meta_by_hash(&change.hash()).is_none());
            // 承認や役割の変更と一緒に届いた変更は、それを取り込んだ後に確かめ直すと通る
            if self.held.is_empty() {
                break;
            }
        }
        Ok(())
    }

    /// 最後の引き受けが、今と同じ所有者とメンバーのときのものである鍵
    fn adopted_by(&self, version: &[ChangeHash]) -> Option<HashSet<KeyId>> {
        let heads: Vec<_> = version.iter().map(|hash| hash.0).collect();
        let now = Membership::at(&self.document, &heads);
        let is_current = |records: &[SignatureRecord]| {
            let mut records = records.iter().rev();
            let last = records.find(|record| record.kind == RecordKind::Adopt);
            last.is_some_and(|record| Membership::at(&self.document, &record.hashes) == now)
        };
        now.has_members().then(|| {
            self.records
                .iter()
                .filter(|(_, records)| is_current(records))
                .map(|(key, _)| *key)
                .collect()
        })
    }

    fn read(&mut self, kind: DocumentKind) -> Result<(), DocumentError> {
        let version = self.document.get_heads();
        let mut contents = Contents {
            adopted_by: match kind {
                DocumentKind::Project => self.adopted_by(&version),
                _ => None,
            },
            version,
            roots: roots_of(&self.document)?,
            ..Contents::default()
        };
        match kind {
            DocumentKind::Project => {
                if let Some(read) = ProjectContents::read(&self.document).map_err(unreadable)? {
                    contents.tag_names = read
                        .tags
                        .iter()
                        .map(|tag| (tag.id, tag.name.clone()))
                        .collect();
                    contents.project = Some(tree_of(read)?);
                    let members = member_ids(&self.document)?;
                    let owner = contents.project.as_ref().and_then(|tree| tree.owner_id);
                    contents.people = members.into_iter().chain(owner).collect();
                }
            }
            DocumentKind::Preferences => {
                contents.asked = server_spaces_in(&self.document).map_err(unreadable)?;
            }
            DocumentKind::Profile => {}
        }
        self.contents = Arc::new(contents);
        Ok(())
    }

    /// 写しを取り直すほど変更が増えていれば、写し
    fn copy_if_due(&mut self) -> Option<AssembledCopy> {
        if self.changes_since_copy < CHANGES_PER_COPY {
            return None;
        }
        self.changes_since_copy = 0;
        Some(AssembledCopy {
            seq: self.seq,
            document: self.document.save(),
            held: self
                .held
                .iter()
                .map(|change| change.raw_bytes().to_vec())
                .collect(),
        })
    }
}

fn roots_of(document: &Automerge) -> Result<Vec<Principal>, DocumentError> {
    let roots = signing_roots_in(document).map_err(unreadable)?;
    Ok(roots
        .into_iter()
        .filter_map(|root| {
            Some(Principal {
                user: root.user_id,
                root: KeyId::from_hex(&root.root).ok()?,
            })
        })
        .collect())
}

/// 退出した人と外された人を除いたメンバー。取り込むときの判定と同じく、キーで見分ける
fn member_ids(document: &Automerge) -> Result<Vec<UserId>, DocumentError> {
    let members = document
        .get(automerge::ROOT, "members")
        .map_err(unreadable)?;
    let Some((Value::Object(ObjType::Map), members)) = members else {
        return Ok(Vec::new());
    };
    let members = read_map(document, &members);
    Ok(members
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, member)| member["deleted"] != true)
        .filter_map(|(user, _)| UserId::try_from_str(user).ok())
        .collect())
}

/// `document` の `base` の版から枝分かれした変更を作り、端末が取り込めるものかを確かめる
fn draft_in<T>(
    document: &Automerge,
    base: &[ChangeHash],
    user: UserId,
    doc_type: &DocumentType,
    write: impl FnOnce(&mut Draft<'_>) -> Result<T, AutomergeError>,
) -> Result<(Option<Change>, T), DocumentError> {
    let mut written = document.clone();
    let mut result = None;
    let change = write_at(&mut written, base, user, |draft| {
        result = Some(write(draft)?);
        Ok(())
    })
    .map_err(|error| DocumentError::Unfit(error.to_string()))?;
    if let Some(change) = &change
        && !may_write(document, &written, change, user, doc_type)
    {
        return Err(StoreError::NotAWriter.into());
    }
    let result = result.ok_or_else(|| unreadable("nothing was written"))?;
    Ok((change, result))
}

/// `document` に `change` を足した `written` を、端末が `user` の変更として取り込むか
fn may_write(
    document: &Automerge,
    written: &Automerge,
    change: &Change,
    user: UserId,
    doc_type: &DocumentType,
) -> bool {
    // 署名するのは荷にするとき。ここでは、`user` が署名したものとして中身だけを見る
    let claim = ChangeClaim {
        user,
        key: KeyId([0; 32]),
        role: KeyRole::Server,
    };
    let authentication = Authentication {
        claims: HashMap::from([(change.hash().0, vec![claim])]),
        adopted: Vec::new(),
    };
    let (_, accepted) =
        verify_incoming(document, written, &authentication, document_rules(doc_type));
    accepted.len() == 1
}

/// 文書の、署名と置き場での ID
pub fn doc_id(doc_type: &DocumentType) -> SignedDocumentId {
    SignedDocumentId::for_filename(&doc_type.filename())
}

/// 個人設定の文書 `preferences` の持ち主が、プロジェクトの置き場 `space` への参加を頼んだか
pub fn has_asked(preferences: &Contents, space: &VisibleSpace) -> bool {
    preferences.asked.iter().any(|entry| {
        entry.space_id == space.version.space.0
            && entry.stage != JoinStage::Left
            && space.version.doc == doc_id(&DocumentType::Project(entry.project_id))
    })
}

/// 何の文書か。中身が `doc` のものでなければ `None`
fn document_type(
    kind: DocumentKind,
    doc: SignedDocumentId,
    content: &Automerge,
    keys: &[KeyList],
) -> Option<DocumentType> {
    let owner = keys.first()?.user;
    let doc_type = match kind {
        DocumentKind::Project => {
            let root = read_map(content, &automerge::ROOT);
            DocumentType::Project(ProjectId::try_from_str(root.get("id")?.as_str()?).ok()?)
        }
        DocumentKind::Profile => DocumentType::Profile(owner),
        DocumentKind::Preferences => DocumentType::Preferences(owner),
    };
    (doc_id(&doc_type) == doc).then_some(doc_type)
}

/// 端末がデータベースから読むときと同じ木（アーカイブしたリストとタスクは読まない）
fn tree_of(read: ProjectContents) -> Result<ProjectTree, DocumentError> {
    let ProjectContents {
        project,
        mut task_lists,
        mut tasks,
        mut recurrence_rules,
        ..
    } = read;
    task_lists.retain(|list| !list.is_archived);
    tasks.retain(|task| !task.is_archived);
    if is_too_deep(&tasks) {
        return Err(unreadable("the tasks are nested too deeply"));
    }
    let trees = tasks
        .into_iter()
        .map(|task| {
            let rule = recurrence_rules.remove(&task.id);
            to_tree(task, rule)
        })
        .collect();
    let tasks = assemble(task_lists, trees);
    Ok(ProjectTree {
        id: project.id,
        name: project.name,
        description: project.description,
        color: project.color,
        order_index: project.order_index,
        is_archived: project.is_archived,
        status: project.status,
        owner_id: project.owner_id,
        created_at: project.created_at,
        updated_at: project.updated_at,
        deleted: project.deleted,
        updated_by: project.updated_by,
        task_lists: tasks.task_lists,
        tasks: tasks.tasks,
    })
}

fn is_too_deep(tasks: &[Task]) -> bool {
    let parents: HashMap<TaskId, TaskId> = tasks
        .iter()
        .filter_map(|task| Some((task.id, task.parent_task_id?)))
        .collect();
    // 深さを確かめ終えたタスク。同じ親を何度もたどらない
    let mut depths: HashMap<TaskId, usize> = HashMap::new();
    for task in tasks {
        let mut path = Vec::new();
        let mut on_path = HashSet::new();
        let mut current = Some(task.id);
        let mut depth = 0;
        while let Some(id) = current {
            if let Some(known) = depths.get(&id) {
                depth = *known;
                break;
            }
            // 輪は 1 か所で切れるので、長さがそのまま深さになる
            if !on_path.insert(id) {
                break;
            }
            path.push(id);
            current = parents.get(&id).copied();
        }
        for id in path.into_iter().rev() {
            depth += 1;
            depths.insert(id, depth);
        }
        if depth > MAX_TASK_DEPTH {
            return true;
        }
    }
    false
}
