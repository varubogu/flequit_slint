//! ブラウザからの読み書き
//!
//! ブラウザには文書も鍵も渡さない。組み立てた文書（[`crate::documents`]）をエンティティにして渡し、受け取った変更を
//! 文書に書いて、利用者から委ねられた鍵で署名する。
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「読み書き」

use std::collections::HashSet;
use std::time::{Duration, Instant};

use automerge::ChangeHash;
use flequit_infrastructure_automerge::errors::automerge_error::AutomergeError;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::infrastructure::draft::Draft;
use flequit_infrastructure_automerge::infrastructure::server_spaces::JoinStage;
use flequit_infrastructure_automerge::infrastructure::task_projects::contents::ProjectRecords;
use flequit_infrastructure_automerge::infrastructure::user_preferences::tag_bookmark::tag_bookmarks_in;
use flequit_infrastructure_automerge::infrastructure::users::user::user_in;
use flequit_infrastructure_automerge::signatures::KeyId;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::ProjectId;
use flequit_sync::{ContentMode, DocumentKind, Principal};
use flequit_web_api::{
    Contents, Document, DocumentId, DocumentSummary, DocumentVersion, DocumentWrite, Edits,
    PreferencesContents, PreferencesEdit, ProjectContents, ProjectEdit, WriteRequest, Written,
};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::documents::{DocumentError, Documents, doc_id, has_asked};
use crate::store::{SpaceVersion, Store, StoreError, VisibleSpace};

/// 1 つの要求の間、文書の組み立てを待つ時間
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Debug, Error)]
pub enum WebError {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("invalid request: {0}")]
    Invalid(String),
}

impl From<StoreError> for WebError {
    fn from(error: StoreError) -> Self {
        Self::Document(error.into())
    }
}

/// ブラウザからの読み書きを受け持つ所
pub struct Web {
    store: Store,
    documents: Documents,
}

/// 要求 1 つの、待ってよい残り
#[derive(Clone, Copy)]
struct Deadline(Instant);

impl Deadline {
    fn start() -> Self {
        Self(Instant::now() + PATIENCE)
    }

    fn left(self) -> Duration {
        self.0.saturating_duration_since(Instant::now())
    }
}

/// ある人に見せてよいもの
struct Shelf {
    /// 自分が載せたか、自分が参加を頼んだプロジェクト
    projects: Vec<VisibleSpace>,
    /// ほかの種類の置き場
    others: Vec<VisibleSpace>,
    /// 参加を頼んだプロジェクトの所有者
    hosts: Vec<Principal>,
    has_unreadable: bool,
}

impl Web {
    pub fn new(store: Store, documents: Documents) -> Self {
        Self { store, documents }
    }

    /// 読める文書と、それぞれの今の版
    pub async fn list(&self, actor: &Principal) -> Result<flequit_web_api::Documents, WebError> {
        let deadline = Deadline::start();
        let shelf = self.shelf(actor, deadline).await?;
        let mut list = flequit_web_api::Documents {
            documents: Vec::new(),
            is_preparing: false,
            has_unreadable: shelf.has_unreadable,
        };
        let mut known: HashSet<Principal> = shelf.hosts.iter().copied().collect();
        for space in &shelf.projects {
            let contents = self
                .documents
                .contents(space.version.space, deadline.left());
            let Some(contents) = note(contents.await, &mut list)? else {
                continue;
            };
            known.extend(&contents.roots);
            // 基本情報がまだ届いていないプロジェクトは、届いたときの更新の通知で現れる
            if let Some(project) = &contents.project {
                list.documents.push(DocumentSummary {
                    document: DocumentId::Project(project.id),
                    version: version_of(&contents.version),
                });
            }
        }
        for space in &shelf.others {
            let Some(document) = personal(actor, space, &known) else {
                continue;
            };
            let contents = self
                .documents
                .contents(space.version.space, deadline.left());
            if let Some(contents) = note(contents.await, &mut list)? {
                list.documents.push(DocumentSummary {
                    document,
                    version: version_of(&contents.version),
                });
            }
        }
        Ok(list)
    }

    pub async fn read(&self, actor: &Principal, id: DocumentId) -> Result<Document, WebError> {
        let deadline = Deadline::start();
        let shelf = self.shelf(actor, deadline).await?;
        let space = self.find(actor, &shelf, id, deadline).await?;
        let found = self
            .documents
            .read(space.space, deadline.left(), move |document| {
                let contents = match id {
                    DocumentId::Project(_) => ProjectRecords::read(document)?
                        .map(|records| Contents::Project(Box::new(project_of(records)))),
                    DocumentId::Profile(user) => user_in(document, &user)?.map(|user| {
                        Contents::Profile(Box::new(User {
                            signing_root: None,
                            signing_keys: Vec::new(),
                            ..user
                        }))
                    }),
                    DocumentId::Preferences(_) => {
                        Some(Contents::Preferences(PreferencesContents {
                            tag_bookmarks: tag_bookmarks_in(document)?,
                        }))
                    }
                };
                Ok(contents.map(|contents| Document {
                    version: version_of(&document.get_heads()),
                    contents,
                }))
            })
            .await?;
        Ok(found.ok_or(StoreError::NotFound)?)
    }

    /// `request` を全部書くか、何も書かない。`store` は、書いた本人に通知しないもの（[`Store::acting_in`]）
    pub async fn write(
        &self,
        store: &Store,
        actor: &Principal,
        request: WriteRequest,
    ) -> Result<Written, WebError> {
        let deadline = Deadline::start();
        self.store.readable_only().await?;
        let digest: [u8; 32] = Sha256::digest(
            serde_json::to_vec(&request).map_err(|e| WebError::Invalid(e.to_string()))?,
        )
        .into();
        let bases: Vec<DocumentVersion> = request
            .writes
            .iter()
            .map(|write| write.base.clone())
            .collect();
        if let Some(done) = store.written_from_web(actor, request.id, &digest).await? {
            return Ok(answer(done, bases));
        }
        let shelf = self.shelf(actor, deadline).await?;
        let mut changes = Vec::with_capacity(request.writes.len());
        let mut named = HashSet::new();
        for DocumentWrite { base, edits } in request.writes {
            let id = match &edits {
                Edits::Project { project_id, .. } => DocumentId::Project(*project_id),
                Edits::Profile { .. } => DocumentId::Profile(actor.user),
                Edits::Preferences { .. } => DocumentId::Preferences(actor.user),
            };
            if !named.insert(id) {
                return Err(WebError::Invalid("a document is written twice".into()));
            }
            check(actor, &edits)?;
            let space = self.find(actor, &shelf, id, deadline).await?.space;
            let change = self
                .documents
                .draft(
                    space,
                    type_of(id),
                    parse_version(&base)?,
                    actor.user,
                    deadline.left(),
                    move |draft| apply(draft, &edits),
                )
                .await?;
            changes.push((space, change));
        }
        let done = store
            .write_from_web(actor, request.id, &digest, &changes)
            .await?;
        Ok(answer(done, bases))
    }

    async fn shelf(&self, actor: &Principal, deadline: Deadline) -> Result<Shelf, WebError> {
        self.store.readable_only().await?;
        let mut spaces = self.store.visible_spaces(actor).await?;
        spaces.retain(|space| space.version.mode == ContentMode::Readable);
        let (mut projects, others): (Vec<_>, Vec<_>) = spaces
            .into_iter()
            .partition(|space| space.version.kind == DocumentKind::Project);
        let mut hosts = Vec::new();
        let mut has_unreadable = false;
        // だれでも、相手に断りなく一覧に載せられる。自分で載せたのでなければ、自分が参加を頼んだものだけにする
        if projects.iter().any(|space| !space.is_own) {
            let own = DocumentId::Preferences(actor.user);
            let preferences = others
                .iter()
                .find(|space| personal(actor, space, &HashSet::new()) == Some(own));
            let asked = match preferences {
                None => None,
                Some(space) => {
                    let contents = self
                        .documents
                        .contents(space.version.space, deadline.left());
                    match contents.await {
                        Ok(contents) => Some(contents),
                        Err(DocumentError::Unreadable(error)) => {
                            tracing::error!(%error, "cannot put the preferences together");
                            has_unreadable = true;
                            None
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            };
            projects.retain(|space| {
                space.is_own || asked.as_ref().is_some_and(|asked| has_asked(asked, space))
            });
            hosts = asked
                .iter()
                .flat_map(|asked| &asked.asked)
                .filter(|entry| entry.stage != JoinStage::Left)
                .filter_map(|entry| {
                    Some(Principal {
                        user: entry.owner_id,
                        root: KeyId::from_hex(&entry.owner_root).ok()?,
                    })
                })
                .collect();
        }
        Ok(Shelf {
            projects,
            others,
            hosts,
            has_unreadable,
        })
    }

    /// `id` の文書の置き場。見せてはいけないものは、無いものとして扱う
    async fn find(
        &self,
        actor: &Principal,
        shelf: &Shelf,
        id: DocumentId,
        deadline: Deadline,
    ) -> Result<SpaceVersion, WebError> {
        let doc = doc_id(&type_of(id));
        let mut known: HashSet<Principal> = shelf.hosts.iter().copied().collect();
        let found = match id {
            DocumentId::Project(_) => shelf.projects.iter().find(|space| space.version.doc == doc),
            DocumentId::Profile(user) if user != actor.user => {
                for space in &shelf.projects {
                    let contents = self
                        .documents
                        .contents(space.version.space, deadline.left());
                    match contents.await {
                        Ok(contents) => known.extend(&contents.roots),
                        Err(DocumentError::Unreadable(_)) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                shelf
                    .others
                    .iter()
                    .find(|space| personal(actor, space, &known) == Some(id))
            }
            DocumentId::Profile(_) | DocumentId::Preferences(_) => shelf
                .others
                .iter()
                .find(|space| personal(actor, space, &known) == Some(id)),
        };
        Ok(found.ok_or(StoreError::NotFound)?.version.clone())
    }
}

/// 組み立てられなかったことを `list` に書く。一覧のほかの文書は返せるようにする
fn note<T>(
    result: Result<T, DocumentError>,
    list: &mut flequit_web_api::Documents,
) -> Result<Option<T>, WebError> {
    match result {
        Ok(value) => return Ok(Some(value)),
        Err(DocumentError::NotReady) => list.is_preparing = true,
        // 尋ねた後で切り替わったか、消された
        Err(DocumentError::Sealed | DocumentError::Store(StoreError::NotFound)) => {}
        Err(DocumentError::Store(error)) => return Err(error.into()),
        Err(error) => {
            tracing::error!(%error, "cannot put a document together");
            list.has_unreadable = true;
        }
    }
    Ok(None)
}

/// プロジェクトでない置き場が、`actor` に見せてよいどの文書か。`known` は、プロジェクトを共有している人
fn personal(
    actor: &Principal,
    space: &VisibleSpace,
    known: &HashSet<Principal>,
) -> Option<DocumentId> {
    let owner = space.owner.user;
    let id = match space.version.kind {
        DocumentKind::Project => return None,
        DocumentKind::Preferences => DocumentId::Preferences(owner),
        DocumentKind::Profile => DocumentId::Profile(owner),
    };
    let is_shown = space.is_own
        || matches!(id, DocumentId::Profile(_))
            && space.owner != *actor
            && known.contains(&space.owner);
    (is_shown && space.version.doc == doc_id(&type_of(id))).then_some(id)
}

fn type_of(id: DocumentId) -> DocumentType {
    match id {
        DocumentId::Project(project) => DocumentType::Project(project),
        DocumentId::Profile(user) => DocumentType::Profile(user),
        DocumentId::Preferences(user) => DocumentType::Preferences(user),
    }
}

fn version_of(heads: &[ChangeHash]) -> DocumentVersion {
    let mut heads: Vec<String> = heads.iter().map(|hash| hex::encode(hash.0)).collect();
    heads.sort_unstable();
    DocumentVersion(heads)
}

fn parse_version(version: &DocumentVersion) -> Result<Vec<ChangeHash>, WebError> {
    let heads: Option<HashSet<ChangeHash>> = version
        .0
        .iter()
        .map(|hash| Some(ChangeHash(hex::decode(hash).ok()?.try_into().ok()?)))
        .collect();
    heads
        .map(|heads| heads.into_iter().collect())
        .ok_or_else(|| WebError::Invalid("the version is malformed".into()))
}

/// 書いた文書は、元の版にその変更だけを足した時点になる
fn answer(changes: Vec<Option<String>>, bases: Vec<DocumentVersion>) -> Written {
    Written {
        versions: changes
            .into_iter()
            .zip(bases)
            .map(|(change, base)| match change {
                Some(change) => DocumentVersion(vec![change]),
                None => base,
            })
            .collect(),
    }
}

fn project_of(records: ProjectRecords) -> ProjectContents {
    let ProjectRecords {
        project,
        members,
        task_lists,
        tags,
        tasks,
        recurrence_rules,
        task_tags,
        task_assignments,
        task_recurrences,
    } = records;
    ProjectContents {
        project,
        members,
        task_lists,
        tags,
        tasks,
        recurrence_rules,
        task_tags,
        task_assignments,
        task_recurrences,
    }
}

/// 別の文書のものを書こうとしていないか
fn check(actor: &Principal, edits: &Edits) -> Result<(), WebError> {
    let belongs = match edits {
        Edits::Project { project_id, edits } => {
            edits.iter().all(|edit| is_part_of(project_id, edit))
        }
        Edits::Profile { user } => user.id == actor.user,
        Edits::Preferences { .. } => true,
    };
    match belongs {
        true => Ok(()),
        false => Err(WebError::Invalid(
            "an edit belongs to another document".into(),
        )),
    }
}

fn is_part_of(project: &ProjectId, edit: &ProjectEdit) -> bool {
    match edit {
        ProjectEdit::PutProject(entity) => entity.id == *project,
        ProjectEdit::PutTaskList(entity) => entity.project_id == *project,
        ProjectEdit::PutTask(entity) => entity.project_id == *project,
        _ => true,
    }
}

fn apply(draft: &mut Draft<'_>, edits: &Edits) -> Result<(), AutomergeError> {
    match edits {
        Edits::Project { edits, .. } => edits.iter().try_for_each(|edit| match edit {
            ProjectEdit::PutProject(project) => draft.put_project(project),
            ProjectEdit::PutTaskList(task_list) => draft.put_task_list(task_list),
            ProjectEdit::RemoveTaskList(id) => draft.remove_task_list(id),
            ProjectEdit::PutTag(tag) => draft.put_tag(tag),
            ProjectEdit::RemoveTag(id) => draft.remove_tag(id),
            ProjectEdit::PutTask(task) => draft.put_task(task),
            ProjectEdit::RemoveTask(id) => draft.remove_task(id),
            ProjectEdit::PutRecurrenceRule(rule) => draft.put_recurrence_rule(rule),
            ProjectEdit::RemoveRecurrenceRule(id) => draft.remove_recurrence_rule(id),
            ProjectEdit::PutTaskTag(relation) => draft.put_task_tag(relation),
            ProjectEdit::RemoveTaskTag { task_id, tag_id } => {
                draft.remove_task_tag(task_id, tag_id)
            }
            ProjectEdit::PutTaskAssignment(relation) => draft.put_task_assignment(relation),
            ProjectEdit::RemoveTaskAssignment { task_id, user_id } => {
                draft.remove_task_assignment(task_id, user_id)
            }
            ProjectEdit::PutTaskRecurrence(relation) => draft.put_task_recurrence(relation),
            ProjectEdit::RemoveTaskRecurrence { task_id } => draft.remove_task_recurrence(task_id),
        }),
        Edits::Profile { user } => draft.put_user(user),
        Edits::Preferences { edits } => edits.iter().try_for_each(|edit| match edit {
            PreferencesEdit::PutTagBookmark(bookmark) => draft.put_tag_bookmark(bookmark),
            PreferencesEdit::RemoveTagBookmark { project_id, tag_id } => {
                draft.remove_tag_bookmark(project_id, tag_id)
            }
        }),
    }
}
