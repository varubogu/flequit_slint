//! ブラウザからの読み書き
//!
//! ブラウザには文書も鍵も渡さない。組み立てた文書（[`crate::documents`]）をエンティティにして渡し、受け取った変更を
//! 文書に書いて、利用者から委ねられた鍵で署名する。
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「読み書き」

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use automerge::ChangeHash;
use chrono::Utc;
use flequit_infrastructure_automerge::errors::automerge_error::AutomergeError;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::infrastructure::draft::Draft;
use flequit_infrastructure_automerge::infrastructure::server_spaces::{
    JoinStage, ServerSpace, server_spaces_in,
};
use flequit_infrastructure_automerge::infrastructure::task_projects::contents::ProjectRecords;
use flequit_infrastructure_automerge::infrastructure::user_preferences::tag_bookmark::tag_bookmarks_in;
use flequit_infrastructure_automerge::infrastructure::users::user::user_in;
use flequit_infrastructure_automerge::signatures::{self, KeyId};
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_sync::{ContentMode, DocumentKind, Principal, SpaceId};
use flequit_web_api::{
    AskToJoin, AskedProject, Contents, Document, DocumentId, DocumentSummary, DocumentVersion,
    DocumentWrite, Edits, JoinRequest, JoinRequests, PreferencesContents, PreferencesEdit,
    ProjectContents, ProjectEdit, WriteRequest, Written,
};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::documents::{Contents as DocumentContents, DocumentError, Documents, doc_id, has_asked};
use crate::store::{
    FirstDocument, Joining, Membership, Session, SpaceVersion, Store, StoreError, VisibleSpace,
    WebBatch, WebChange, WebPlace, WebStart,
};

/// 1 つの要求の間、文書の組み立てを待つ時間
const PATIENCE: Duration = Duration::from_secs(10);

/// 始めるときに受け付ける名前の長さ
const MAX_NAME: usize = 100;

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
    /// 参加を頼んだ置き場。やめたものは除く
    asked: Vec<ServerSpace>,
    has_unreadable: bool,
}

impl Shelf {
    /// 参加を頼んだプロジェクトの所有者
    fn hosts(&self) -> impl Iterator<Item = Principal> + '_ {
        self.asked.iter().filter_map(host_of)
    }

    /// 自分の個人設定かプロフィールの置き場
    fn own(&self, actor: &Principal, id: DocumentId) -> Option<&VisibleSpace> {
        let mut others = self.others.iter();
        others.find(|space| personal(actor, space, &HashSet::new()) == Some(id))
    }
}

fn host_of(entry: &ServerSpace) -> Option<Principal> {
    Some(Principal {
        user: entry.owner_id,
        root: KeyId::from_hex(&entry.owner_root).ok()?,
    })
}

fn waiting(asked: &[ServerSpace]) -> impl Iterator<Item = &ServerSpace> {
    let is_waiting = |entry: &&ServerSpace| entry.stage == JoinStage::Waiting;
    asked.iter().filter(is_waiting)
}

/// 承認された後の、まだ済んでいない後始末
#[derive(Default)]
struct LooseEnds {
    /// もう読めるのに、承認を待っていることになっている置き場
    joined: Vec<ServerSpace>,
    /// 自分のプロフィールを、まだ見せていない人
    shown_to: Vec<Principal>,
    /// もう見せる理由のない人
    hidden_from: Vec<UserId>,
    /// メンバーが変わってから、まだ引き受けていないプロジェクトと、引き受ける先頭
    adopted: Vec<(SpaceId, Vec<signatures::ChangeHash>)>,
}

impl LooseEnds {
    fn is_empty(&self) -> bool {
        self.joined.is_empty()
            && self.shown_to.is_empty()
            && self.hidden_from.is_empty()
            && self.adopted.is_empty()
    }
}

/// プロジェクトの共有の様子
#[derive(Default)]
struct Shared {
    /// プロジェクトを共有している人のうち、起点の分かる人
    companions: HashSet<Principal>,
    /// 共有したことのある、自分のプロジェクト
    owned: Vec<(SpaceId, Arc<DocumentContents>)>,
    /// 組み立てられなかったプロジェクトがある
    is_partial: bool,
}

impl Shared {
    fn note(&mut self, actor: &Principal, space: &VisibleSpace, contents: &Arc<DocumentContents>) {
        let is_with = |person: &UserId| contents.people.contains(person);
        if !is_with(&actor.user) {
            return;
        }
        let known = contents.roots.iter().copied().chain([space.owner]);
        self.companions
            .extend(known.filter(|person| person.user != actor.user && is_with(&person.user)));
        let owner = contents.project.as_ref().and_then(|tree| tree.owner_id);
        if space.owner == *actor && owner == Some(actor.user) && contents.adopted_by.is_some() {
            self.owned.push((space.version.space, contents.clone()));
        }
    }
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
            is_unsettled: false,
        };
        let mut known: HashSet<Principal> = shelf.hosts().collect();
        let mut shared = Shared::default();
        for space in &shelf.projects {
            let contents = self
                .documents
                .contents(space.version.space, deadline.left());
            let Some(contents) = note(contents.await, &mut list)? else {
                continue;
            };
            known.extend(&contents.roots);
            shared.note(actor, space, &contents);
            // 基本情報がまだ届いていないプロジェクトは、届いたときの更新の通知で現れる
            if let Some(project) = &contents.project {
                list.documents.push(DocumentSummary {
                    document: DocumentId::Project(project.id),
                    version: version_of(&contents.version),
                    space_id: space.is_own.then_some(space.version.space.0),
                });
            }
        }
        shared.is_partial = list.is_preparing || list.has_unreadable;
        let loose = self.loose_ends(actor, &shelf, shared, deadline);
        list.is_unsettled = !loose.await?.is_empty();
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
                    space_id: None,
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
                            asked: server_spaces_in(document)?
                                .into_iter()
                                .filter(|entry| entry.stage != JoinStage::Left)
                                .map(|entry| AskedProject {
                                    project_id: entry.project_id,
                                    is_waiting: entry.stage == JoinStage::Waiting,
                                })
                                .collect(),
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
            let base = parse_version(&base)?;
            let author = *actor;
            let found = self.find(actor, &shelf, id, deadline).await;
            let (place, (change, members)) = match found {
                Err(WebError::Document(DocumentError::Store(StoreError::NotFound)))
                    if base.is_empty() && matches!(id, DocumentId::Project(_)) =>
                {
                    let is_created = matches!(&edits, Edits::Project { edits, .. }
                        if matches!(edits.first(), Some(ProjectEdit::PutProject(_))));
                    if !is_created {
                        return Err(WebError::Invalid("a new project comes first".into()));
                    }
                    let write = move |draft: &mut Draft<'_>| {
                        if let Edits::Project { edits, .. } = &edits
                            && let Some(ProjectEdit::PutProject(project)) = edits.first()
                        {
                            draft.create_project(project)?;
                        }
                        apply(draft, &author, &edits)
                    };
                    let doc_type = type_of(id);
                    let place = WebPlace::NewProject(doc_id(&doc_type));
                    let documents = &self.documents;
                    let drafted = documents.draft_new(doc_type, actor.user, write).await?;
                    (place, drafted)
                }
                found => {
                    let space = found?.space;
                    let drafted = self
                        .documents
                        .draft(
                            space,
                            type_of(id),
                            base,
                            actor.user,
                            deadline.left(),
                            move |draft| apply(draft, &author, &edits),
                        )
                        .await?;
                    (WebPlace::Space(space), drafted)
                }
            };
            changes.push(WebChange {
                place,
                change,
                members,
            });
        }
        let profile = doc_id(&DocumentType::Profile(actor.user));
        let batch = WebBatch {
            changes,
            ..WebBatch::default()
        };
        let done = store
            .write_from_web(actor, profile, request.id, &digest, &batch)
            .await?;
        Ok(answer(done, bases))
    }

    /// `actor` が所有するプロジェクトへの、参加の依頼
    pub async fn join_requests(&self, actor: &Principal) -> Result<JoinRequests, WebError> {
        let deadline = Deadline::start();
        let shelf = self.shelf(actor, deadline).await?;
        let mut requests = Vec::new();
        for space in shelf.projects.iter().filter(|space| space.is_own) {
            let id = space.version.space;
            let asking = self.store.member_requests(actor, id).await?;
            if asking.is_empty() {
                continue;
            }
            let contents = self.documents.contents(id, deadline.left()).await?;
            let Some(project) = &contents.project else {
                continue;
            };
            requests.extend(asking.into_iter().map(|request| JoinRequest {
                project_id: project.id,
                user_id: request.principal.user,
                root: request.principal.root.to_hex(),
                display_name: request.display_name,
            }));
        }
        Ok(JoinRequests { requests })
    }

    /// 参加の依頼を断る
    pub async fn decline(
        &self,
        store: &Store,
        actor: &Principal,
        project: ProjectId,
        requester: &Principal,
    ) -> Result<(), WebError> {
        let deadline = Deadline::start();
        let shelf = self.shelf(actor, deadline).await?;
        let id = DocumentId::Project(project);
        let space = self.find(actor, &shelf, id, deadline).await?.space;
        Ok(store.remove_member_request(actor, space, requester).await?)
    }

    /// アプリを使っていない人のプロフィールと個人設定を作り、`session` のブラウザから使い始められるようにする
    ///
    /// `display_name` は、プロジェクトを共有する相手にも見える。アカウントの名前（メールアドレス）は写さない。
    pub async fn start(
        &self,
        session: &Session,
        server: &str,
        start: &WebStart,
        display_name: &str,
    ) -> Result<(), WebError> {
        let display_name = display_name.trim();
        if display_name.is_empty() || display_name.chars().count() > MAX_NAME {
            return Err(WebError::Invalid("the name does not fit".into()));
        }
        let person = start.principal();
        let now = Utc::now();
        let id = person.user;
        let profile = User {
            id,
            // アプリが作るものと同じ形
            handle_id: format!("user_{}", &id.to_string()[..8]),
            display_name: display_name.into(),
            email: None,
            avatar_url: None,
            bio: None,
            timezone: None,
            is_active: true,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: id,
            signing_root: Some(person.root.to_hex()),
            signing_keys: vec![start.root.to_json(), start.delegation.to_json()],
        };
        let (profile, ()) = self
            .documents
            .draft_new(DocumentType::Profile(id), id, move |draft| {
                draft.create_user(&profile)
            })
            .await?;
        let (preferences, ()) = self
            .documents
            .draft_new(DocumentType::Preferences(id), id, |draft| {
                draft.create_preferences()
            })
            .await?;
        let documents: Vec<FirstDocument> = [
            (DocumentKind::Profile, DocumentType::Profile(id), profile),
            (
                DocumentKind::Preferences,
                DocumentType::Preferences(id),
                preferences,
            ),
        ]
        .into_iter()
        .filter_map(|(kind, doc_type, change)| {
            Some(FirstDocument {
                kind,
                doc: doc_id(&doc_type),
                change: change?,
            })
        })
        .collect();
        Ok(self
            .store
            .start_on_web(session, server, start, &documents)
            .await?)
    }

    /// サーバだけが知っている鍵の一覧の項目を、`actor` のプロフィールに足す
    ///
    /// プロフィールに無い鍵の変更は、ほかの端末が確かめられない。端末があれば、同期のときに端末が足す。
    pub async fn carry_keys(&self, actor: &Principal) -> Result<(), WebError> {
        let deadline = Deadline::start();
        let shelf = self.shelf(actor, deadline).await?;
        let id = DocumentId::Profile(actor.user);
        let space = self.find(actor, &shelf, id, deadline).await?.space;
        let contents = self.documents.contents(space, deadline.left()).await?;
        let entries: Vec<String> = self
            .store
            .key_entries(actor)
            .await?
            .iter()
            .map(|entry| entry.to_json())
            .collect();
        let doc_type = DocumentType::Profile(actor.user);
        let (change, ()) = self
            .documents
            .draft(
                space,
                doc_type.clone(),
                contents.version.clone(),
                actor.user,
                deadline.left(),
                move |draft| draft.add_signing_keys(&entries),
            )
            .await?;
        let write = WebChange {
            place: WebPlace::Space(space),
            change,
            members: Vec::new(),
        };
        let batch = WebBatch {
            changes: vec![write],
            ..WebBatch::default()
        };
        write_once(&self.store, actor, &batch).await
    }

    /// 招待コードにある置き場への参加を頼む。招待コードの所有者の置き場でなければ、無いものとして断る
    ///
    /// 頼んだことを個人設定に残し、承認する所有者にプロフィールを見せる。
    pub async fn ask_to_join(
        &self,
        store: &Store,
        actor: &Principal,
        ask: &AskToJoin,
    ) -> Result<(), WebError> {
        let deadline = Deadline::start();
        self.store.readable_only().await?;
        let owner = Principal {
            user: ask.owner_id,
            root: KeyId::from_hex(&ask.owner_root).map_err(|e| WebError::Invalid(e.to_string()))?,
        };
        if owner.user == actor.user {
            return Err(WebError::Invalid("this is one's own project".into()));
        }
        let space = SpaceId(ask.space_id);
        let doc = doc_id(&DocumentType::Project(ask.project_id));
        if !self.store.is_space_of(&owner, space, doc).await? {
            return Err(StoreError::NotFound.into());
        }
        let entry = ServerSpace {
            space_id: ask.space_id,
            project_id: ask.project_id,
            owner_id: owner.user,
            owner_root: owner.root.to_hex(),
            stage: JoinStage::Waiting,
            updated_at: Utc::now(),
            updated_by: actor.user,
        };
        let shelf = self.shelf(actor, deadline).await?;
        let noted = self.note_asked(actor, &shelf, deadline, vec![entry]);
        let batch = WebBatch {
            changes: vec![noted.await?],
            joining: Some((space, Joining::Ask(ask.display_name.clone()))),
            shown_to: vec![owner],
            ..WebBatch::default()
        };
        write_once(store, actor, &batch).await
    }

    /// 参加の依頼を取り下げる。頼んでいなければ何もしない
    pub async fn withdraw(
        &self,
        store: &Store,
        actor: &Principal,
        project: ProjectId,
    ) -> Result<(), WebError> {
        let deadline = Deadline::start();
        let shelf = self.shelf(actor, deadline).await?;
        let Some(space) = shelf.own(actor, DocumentId::Preferences(actor.user)) else {
            return Ok(());
        };
        let contents = self
            .documents
            .contents(space.version.space, deadline.left())
            .await?;
        for entry in waiting(&contents.asked).filter(|entry| entry.project_id == project) {
            let entry = at_stage(entry, JoinStage::Left);
            let space = SpaceId(entry.space_id);
            let noted = self.note_asked(actor, &shelf, deadline, vec![entry]);
            let batch = WebBatch {
                changes: vec![noted.await?],
                joining: Some((space, Joining::Withdraw)),
                ..WebBatch::default()
            };
            write_once(store, actor, &batch).await?;
        }
        Ok(())
    }

    /// 退出する。所有者は、先に別のメンバーへ引き継ぐ
    pub async fn leave(
        &self,
        store: &Store,
        actor: &Principal,
        project: ProjectId,
    ) -> Result<(), WebError> {
        let deadline = Deadline::start();
        let shelf = self.shelf(actor, deadline).await?;
        let id = DocumentId::Project(project);
        let space = self.find(actor, &shelf, id, deadline).await?.space;
        let contents = self.documents.contents(space, deadline.left()).await?;
        let me = actor.user;
        let (change, _) = self
            .documents
            .draft(
                space,
                type_of(id),
                contents.version.clone(),
                me,
                deadline.left(),
                move |draft| draft.set_member(&me, None),
            )
            .await?;
        let entries = shelf
            .asked
            .iter()
            .filter(|entry| entry.space_id == space.0)
            .map(|entry| at_stage(entry, JoinStage::Left))
            .collect();
        let batch = WebBatch {
            changes: vec![
                WebChange {
                    place: WebPlace::Space(space),
                    change,
                    members: Vec::new(),
                },
                self.note_asked(actor, &shelf, deadline, entries).await?,
            ],
            joining: Some((space, Joining::Leave)),
            ..WebBatch::default()
        };
        write_once(store, actor, &batch).await
    }

    /// 承認された後の後始末をする。無ければ何もしない
    ///
    /// アプリなら同期のときに端末がすること。参加できたことを記録し、プロジェクトを共有している人に自分の
    /// プロフィールを見せ、メンバーの変わったプロジェクトの履歴を所有者として引き受ける。
    pub async fn settle(&self, store: &Store, actor: &Principal) -> Result<(), WebError> {
        let deadline = Deadline::start();
        let shelf = self.shelf(actor, deadline).await?;
        let mut shared = Shared {
            is_partial: shelf.has_unreadable,
            ..Shared::default()
        };
        for space in &shelf.projects {
            let contents = self
                .documents
                .contents(space.version.space, deadline.left());
            match contents.await {
                Ok(contents) => shared.note(actor, space, &contents),
                Err(DocumentError::Store(error)) => return Err(error.into()),
                Err(_) => shared.is_partial = true,
            }
        }
        let loose = self.loose_ends(actor, &shelf, shared, deadline).await?;
        if loose.is_empty() {
            return Ok(());
        }
        let mut changes = Vec::new();
        if !loose.joined.is_empty() {
            let noted = self.note_asked(actor, &shelf, deadline, loose.joined);
            changes.push(noted.await?);
        }
        let batch = WebBatch {
            changes,
            joining: None,
            shown_to: loose.shown_to,
            hidden_from: loose.hidden_from,
            adopted: loose.adopted,
        };
        write_once(store, actor, &batch).await
    }

    async fn loose_ends(
        &self,
        actor: &Principal,
        shelf: &Shelf,
        shared: Shared,
        deadline: Deadline,
    ) -> Result<LooseEnds, WebError> {
        // 委ねられていなければ、どれも書けない
        let key = self.store.existing_web_key(actor).await?;
        let Some(key) = key.filter(|key| key.is_approved) else {
            return Ok(LooseEnds::default());
        };
        let key_id = key.public_key.key_id();
        let is_adopted = |contents: &DocumentContents| {
            let adopted_by = contents.adopted_by.as_ref();
            adopted_by.is_none_or(|keys| keys.contains(&key_id))
        };
        let visible: HashSet<Uuid> = shelf
            .projects
            .iter()
            .map(|space| space.version.space.0)
            .collect();
        let mut loose = LooseEnds {
            joined: waiting(&shelf.asked)
                .filter(|entry| visible.contains(&entry.space_id))
                .map(|entry| at_stage(entry, JoinStage::Joined))
                .collect(),
            adopted: shared
                .owned
                .iter()
                .filter(|(_, contents)| !is_adopted(contents))
                .map(|(space, contents)| {
                    let heads = contents.version.iter().map(|hash| hash.0);
                    (*space, heads.collect())
                })
                .collect(),
            ..LooseEnds::default()
        };
        let Some(profile) = shelf.own(actor, DocumentId::Profile(actor.user)) else {
            return Ok(loose);
        };
        let space = profile.version.space;
        let (viewers, others) = self.store.viewers(actor, space, &shared.companions).await?;
        loose.shown_to = others;
        let extra: Vec<Principal> = viewers.difference(&shared.companions).copied().collect();
        if shared.is_partial || extra.is_empty() {
            return Ok(loose);
        }
        // 端末があれば、見せる相手は端末が決める。サーバの知らない相手（共有フォルダの人など）がいるため
        let preferences = shelf.own(actor, DocumentId::Preferences(actor.user));
        if let Some(preferences) = preferences.filter(|_| !key.has_devices) {
            let space = preferences.version.space;
            // 読めなければ、次の機会に決める
            if let Ok(contents) = self.documents.contents(space, deadline.left()).await {
                // 届くまでは、承認する所有者に見せておく
                let hosts: HashSet<Principal> =
                    waiting(&contents.asked).filter_map(host_of).collect();
                loose.hidden_from = extra
                    .iter()
                    .filter(|person| !hosts.contains(person))
                    .map(|person| person.user)
                    .collect();
            }
        }
        Ok(loose)
    }

    /// 自分の個人設定に、参加を頼んだ置き場の様子を書く
    async fn note_asked(
        &self,
        actor: &Principal,
        shelf: &Shelf,
        deadline: Deadline,
        entries: Vec<ServerSpace>,
    ) -> Result<WebChange, WebError> {
        let id = DocumentId::Preferences(actor.user);
        let space = shelf
            .own(actor, id)
            .ok_or_else(|| WebError::Invalid("the preferences are not on the server yet".into()))?
            .version
            .space;
        let contents = self.documents.contents(space, deadline.left()).await?;
        let (change, ()) = self
            .documents
            .draft(
                space,
                type_of(id),
                contents.version.clone(),
                actor.user,
                deadline.left(),
                move |draft| {
                    for entry in &entries {
                        if entry.stage == JoinStage::Waiting {
                            draft.vouch_for(&entry.owner_id, Some(&entry.owner_root))?;
                        }
                        draft.put_server_space(entry)?;
                    }
                    Ok(())
                },
            )
            .await?;
        Ok(WebChange {
            place: WebPlace::Space(space),
            change,
            members: Vec::new(),
        })
    }

    async fn shelf(&self, actor: &Principal, deadline: Deadline) -> Result<Shelf, WebError> {
        self.store.readable_only().await?;
        let mut spaces = self.store.visible_spaces(actor).await?;
        spaces.retain(|space| space.version.mode == ContentMode::Readable);
        let (mut projects, others): (Vec<_>, Vec<_>) = spaces
            .into_iter()
            .partition(|space| space.version.kind == DocumentKind::Project);
        let mut asked = Vec::new();
        let mut has_unreadable = false;
        // だれでも、相手に断りなく一覧に載せられる。自分で載せたのでなければ、自分が参加を頼んだものだけにする
        if projects.iter().any(|space| !space.is_own) {
            let own = DocumentId::Preferences(actor.user);
            let preferences = others
                .iter()
                .find(|space| personal(actor, space, &HashSet::new()) == Some(own));
            let read = match preferences {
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
                space.is_own || read.as_ref().is_some_and(|read| has_asked(read, space))
            });
            asked = read
                .iter()
                .flat_map(|read| &read.asked)
                .filter(|entry| entry.stage != JoinStage::Left)
                .cloned()
                .collect();
        }
        Ok(Shelf {
            projects,
            others,
            asked,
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
        let mut known: HashSet<Principal> = shelf.hosts().collect();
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

/// 応答が失われても、もう一度頼めば同じ結果になる書き込み
async fn write_once(store: &Store, actor: &Principal, batch: &WebBatch) -> Result<(), WebError> {
    let profile = doc_id(&DocumentType::Profile(actor.user));
    store
        .write_from_web(actor, profile, Uuid::new_v4(), &[0; 32], batch)
        .await?;
    Ok(())
}

fn at_stage(entry: &ServerSpace, stage: JoinStage) -> ServerSpace {
    ServerSpace {
        stage,
        updated_at: Utc::now(),
        ..entry.clone()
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
            for edit in edits {
                if let ProjectEdit::PutMember { user_id, .. }
                | ProjectEdit::RemoveMember { user_id } = edit
                    && *user_id == actor.user
                {
                    return Err(WebError::Invalid(
                        "nobody changes their own membership here".into(),
                    ));
                }
                if let ProjectEdit::PutMember {
                    role: MemberRole::Owner,
                    ..
                } = edit
                {
                    return Err(WebError::Invalid("the owner is not a member".into()));
                }
            }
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

/// 変更を書き、変わったメンバーを返す
fn apply(
    draft: &mut Draft<'_>,
    actor: &Principal,
    edits: &Edits,
) -> Result<Vec<Membership>, AutomergeError> {
    let mut members = Vec::new();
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
            ProjectEdit::PutMember {
                user_id,
                role,
                root,
            } => {
                members.push(give_membership(draft, user_id, *role, root.as_deref())?);
                // メンバーは、所有者の変更も確かめる
                let own = actor.root.to_hex();
                draft.vouch_for(&actor.user, Some(&own)).map(drop)
            }
            ProjectEdit::RemoveMember { user_id } => {
                members.push(Membership::Taken(*user_id));
                draft.set_member(user_id, None).map(drop)
            }
        }),
        Edits::Profile { user } => draft.put_user(user),
        Edits::Preferences { edits } => edits.iter().try_for_each(|edit| match edit {
            PreferencesEdit::PutTagBookmark(bookmark) => draft.put_tag_bookmark(bookmark),
            PreferencesEdit::RemoveTagBookmark { project_id, tag_id } => {
                draft.remove_tag_bookmark(project_id, tag_id)
            }
        }),
    }?;
    Ok(members)
}

fn give_membership(
    draft: &mut Draft<'_>,
    user: &UserId,
    role: MemberRole,
    root: Option<&str>,
) -> Result<Membership, AutomergeError> {
    let root = KeyId::from_hex(&draft.vouch_for(user, root)?)
        .map_err(|error| AutomergeError::InvalidOperation(error.to_string()))?;
    Ok(Membership::Given {
        person: Principal { user: *user, root },
        role,
        was_member: draft.set_member(user, Some(role))?,
    })
}
