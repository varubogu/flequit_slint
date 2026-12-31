//! [`FolderSyncPort`] の実装
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use flequit_infrastructure_automerge::infrastructure::document::Document;
use flequit_infrastructure_automerge::infrastructure::signing_roots::{
    SigningRoot, read_signing_roots, write_signing_roots,
};
use flequit_infrastructure_automerge::infrastructure::task_projects::member::{
    read_members, write_member,
};
use flequit_model::models::task_projects::member::Member;
use flequit_model::types::id_types::{MemberId, ProjectId};
use flequit_model::types::project_types::MemberRole;

use async_trait::async_trait;
use flequit_core::ports::folder_sync::{
    FolderSyncPort, FolderSyncReport, FolderSyncRequest, FolderUser, MemberRequest, PendingDevice,
    ProjectMember, QuarantinedItem,
};
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::signatures::{KeyId, KeyList, PublicKey, confirmation_code};
use flequit_model::types::id_types::{DeviceId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_types::errors::repository_error::RepositoryError;

use super::InfrastructureRepositories;
use crate::automerge_sync::change::project_document_key;
use crate::folder_sync::{
    DeviceRequest, LocalCopies, MemberRequestFile, Quarantine, Rebuild, RebuildMark, Rebuilder,
    SyncFolder, evaluate_key_list, export_document, exported_heads, heads_file, import_document,
    members_dir, peer_projects, users_in_folder, users_in_profile,
};

pub(super) fn not_configured() -> RepositoryError {
    RepositoryError::ConfigurationError("sync needs both SQLite and Automerge storage".to_string())
}

/// 取り込む文書と変更
pub(super) struct Incoming<'a> {
    pub user_id: UserId,
    /// 相手の端末のディレクトリと同じ形のもの
    pub peers: &'a [PathBuf],
    /// `peers` の文書に足して確かめる、単独で届いた変更
    pub loose: &'a HashMap<DocumentType, Vec<Vec<u8>>>,
    pub include_preferences: bool,
    pub member_profiles: &'a [UserId],
    pub skip_projects: &'a HashSet<ProjectId>,
    pub receive_only: Option<&'a HashSet<ProjectId>>,
}

impl Incoming<'_> {
    fn loose(&self, doc_type: &DocumentType) -> &[Vec<u8>] {
        self.loose.get(doc_type).map_or(&[], Vec::as_slice)
    }
}

impl InfrastructureRepositories {
    /// パスで読み書きできない同期フォルダを、`copies` の写しを通して扱う（モバイル）
    pub fn with_folder_copies(mut self, copies: LocalCopies) -> Self {
        self.folder_copies = Some(copies);
        self
    }

    fn sync_folder_at(&self, folder: &Path) -> SyncFolder {
        match &self.folder_copies {
            Some(copies) => SyncFolder::copied(copies.of(folder)),
            None => SyncFolder::new(folder),
        }
    }

    fn rebuilder(&self) -> Result<Rebuilder<'_>, RepositoryError> {
        let documents = self
            .unified_manager
            .document_manager()
            .ok_or_else(not_configured)?;
        let processor = self
            .unified_manager
            .automerge_sync()
            .ok_or_else(not_configured)?;
        Ok(Rebuilder {
            documents: documents.clone(),
            sqlite: self
                .unified_manager
                .sqlite_repositories()
                .ok_or_else(not_configured)?,
            processor,
        })
    }

    /// 手元の②すべての鍵の一覧と起点
    pub(super) async fn key_lists(
        &self,
    ) -> Result<(Vec<KeyList>, HashMap<UserId, String>), RepositoryError> {
        let mut lists = Vec::new();
        let mut roots = HashMap::new();
        for user in self.users.find_all().await? {
            if let Some(root) = &user.signing_root {
                if let Some(list) = evaluate_key_list(user.id, root, &user.signing_keys) {
                    lists.push(list);
                }
                roots.insert(user.id, root.clone());
            }
        }
        Ok((lists, roots))
    }

    pub(super) async fn document(
        &self,
        doc_type: &DocumentType,
    ) -> Result<Document, RepositoryError> {
        let documents = self
            .unified_manager
            .document_manager()
            .ok_or_else(not_configured)?;
        Ok(documents.lock().await.get_or_create(doc_type).await?)
    }

    /// `users` のうち起点を知っているものを、文書の起点の一覧へ `author` として署名付きで書く。
    /// 変わらなければ何も書かない
    pub(super) async fn publish_roots(
        &self,
        document: &Document,
        users: impl IntoIterator<Item = UserId>,
        roots: &HashMap<UserId, String>,
        author: &UserId,
    ) -> Result<(), RepositoryError> {
        let written: HashMap<UserId, String> = read_signing_roots(document)
            .await?
            .into_iter()
            .map(|entry| (entry.user_id, entry.root))
            .collect();
        let now = Utc::now();
        let mut users: Vec<UserId> = users.into_iter().collect();
        users.sort();
        users.dedup();
        let missing: Vec<SigningRoot> = users
            .into_iter()
            .filter_map(|user_id| {
                let root = roots.get(&user_id)?;
                (written.get(&user_id) != Some(root)).then(|| SigningRoot {
                    user_id,
                    root: root.clone(),
                    updated_at: now,
                    updated_by: *author,
                })
            })
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let signing = self.signing_state();
        let before = signing.and_then(|signing| signing.before_apply(document));
        write_signing_roots(document, &missing).await?;
        if let Some(signing) = signing {
            signing.after_apply(document, before);
        }
        Ok(())
    }

    /// `me` が所有者なら、共有しているプロジェクトにメンバーの起点を書く
    pub(super) async fn publish_member_roots(
        &self,
        document: &Document,
        roots: &HashMap<UserId, String>,
        me: &UserId,
    ) -> Result<(), RepositoryError> {
        if project_owner(document).await? != Some(*me) {
            return Ok(());
        }
        let members = read_members(document).await?;
        if members.is_empty() {
            return Ok(());
        }
        // 外れたメンバーの以前の変更も確かめられるよう、削除済みのメンバーも含める
        let users = members.iter().map(|member| member.user_id).chain([*me]);
        self.publish_roots(document, users, roots, me).await
    }

    /// 起点を知らない②のプロフィールを、`folders` から `root` で確かめて取り込む
    pub(super) async fn import_profile(
        &self,
        folders: &[PathBuf],
        loose: &[Vec<u8>],
        user_id: &UserId,
        root: &str,
    ) -> Result<bool, RepositoryError> {
        let documents = self
            .unified_manager
            .document_manager()
            .ok_or_else(not_configured)?
            .clone();
        let profile = DocumentType::Profile(*user_id);
        let filename = profile.filename();
        if !folders
            .iter()
            .any(|folder| folder.join(&filename).is_file())
        {
            return Ok(false);
        }
        let roots = HashMap::from([(*user_id, root.to_string())]);
        import_document(&documents, &profile, folders, loose, &[], &roots).await?;
        let rebuild = self.rebuilder()?.profile(user_id).await?;
        self.note(&mut FolderSyncReport::default(), &profile, rebuild)
    }

    /// 確かめ終えた文書にある起点のうち、手元で知らない②のものを取り込む。取り込めた人数を返す。
    /// すでに知っている②の起点は、違っていても置き換えない
    async fn learn_roots(
        &self,
        document: &Document,
        folders: &[PathBuf],
        me: &UserId,
    ) -> Result<usize, RepositoryError> {
        let entries = read_signing_roots(document).await?;
        if entries.is_empty() {
            return Ok(0);
        }
        let (_, known) = self.key_lists().await?;
        let mut learned = 0;
        for entry in entries {
            if entry.user_id != *me
                && !known.contains_key(&entry.user_id)
                && self
                    .import_profile(folders, &[], &entry.user_id, &entry.root)
                    .await?
            {
                learned += 1;
            }
        }
        Ok(learned)
    }

    /// 届いた文書と変更を、プロフィール → 個人設定 → メンバーのプロフィール → プロジェクトの順に
    /// 確かめて取り込み、SQLite を作り直す
    pub(super) async fn import_peers(
        &self,
        incoming: &Incoming<'_>,
        report: &mut FolderSyncReport,
    ) -> Result<(), RepositoryError> {
        let documents = self
            .unified_manager
            .document_manager()
            .ok_or_else(not_configured)?
            .clone();
        let peers = incoming.peers;
        let rebuilder = self.rebuilder()?;

        // プロフィールを先に取り込む（承認された鍵を、続く文書の確認に使うため）
        let (lists, roots) = self.key_lists().await?;
        let profile = DocumentType::Profile(incoming.user_id);
        let (applied, quarantined) = import_document(
            &documents,
            &profile,
            peers,
            incoming.loose(&profile),
            &lists,
            &roots,
        )
        .await?;
        report.applied_changes += applied;
        report.quarantined_changes += quarantined;
        if self.is_stale(&profile)
            && self.note(
                report,
                &profile,
                rebuilder.profile(&incoming.user_id).await?,
            )?
        {
            report.user_rebuilt = true;
        }

        // 個人設定。自分の他の端末が知っている起点を、メンバーのプロフィールより先に受け取る
        let preferences = DocumentType::Preferences(incoming.user_id);
        let profile_folders: Vec<PathBuf> = peers
            .iter()
            .flat_map(|peer| [peer.clone(), members_dir(peer)])
            .collect();
        if incoming.include_preferences {
            let (lists, roots) = self.key_lists().await?;
            let (applied, quarantined) = import_document(
                &documents,
                &preferences,
                peers,
                incoming.loose(&preferences),
                &lists,
                &roots,
            )
            .await?;
            report.applied_changes += applied;
            report.quarantined_changes += quarantined;
            let document = self.document(&preferences).await?;
            self.learn_roots(&document, &profile_folders, &incoming.user_id)
                .await?;
        }

        // メンバーのプロフィール（鍵の一覧）。起点は承認・参加のときに手元へ入れたもの
        for member in incoming.member_profiles {
            if *member == incoming.user_id {
                continue;
            }
            let (lists, roots) = self.key_lists().await?;
            if !roots.contains_key(member) {
                continue;
            }
            let doc_type = DocumentType::Profile(*member);
            let (applied, quarantined) = import_document(
                &documents,
                &doc_type,
                &profile_folders,
                incoming.loose(&doc_type),
                &lists,
                &roots,
            )
            .await?;
            report.applied_changes += applied;
            report.quarantined_changes += quarantined;
            if self.is_stale(&doc_type) {
                self.note(report, &doc_type, rebuilder.profile(member).await?)?;
            }
        }

        let mut found = peer_projects(peers)?;
        found.extend(RebuildMark::projects(
            self.automerge_dir().ok_or_else(not_configured)?,
        )?);
        let mut projects: Vec<_> = found
            .into_iter()
            .filter(|id| !incoming.skip_projects.contains(id))
            .filter(|id| incoming.receive_only.is_none_or(|only| only.contains(id)))
            .collect();
        projects.sort();
        for project_id in projects {
            let doc_type = DocumentType::Project(project_id);
            let mut total = 0;
            // 取り込んだ文書で新しいメンバーの起点を知ったら、その人の変更を確かめ直す。
            // 1 回ごとに知っている②が増えるので、いつか止まる
            let held = loop {
                let (lists, roots) = self.key_lists().await?;
                let (applied, quarantined) = import_document(
                    &documents,
                    &doc_type,
                    peers,
                    incoming.loose(&doc_type),
                    &lists,
                    &roots,
                )
                .await?;
                total += applied;
                let document = self.document(&doc_type).await?;
                let learned = self
                    .learn_roots(&document, &profile_folders, &incoming.user_id)
                    .await?;
                if learned == 0 {
                    break quarantined;
                }
            };
            report.applied_changes += total;
            report.quarantined_changes += held;
            if self.is_stale(&doc_type)
                && self.note(report, &doc_type, rebuilder.project(&project_id).await?)?
            {
                report.rebuilt_projects.push(project_id);
            }
        }

        // タグのピン留めはタグが要るので、プロジェクトの後に作り直す
        if incoming.include_preferences
            && self.is_stale(&preferences)
            && self.note(
                report,
                &preferences,
                rebuilder.preferences(&incoming.user_id).await?,
            )?
        {
            report.user_rebuilt = true;
        }
        Ok(())
    }

    /// 取り込んだ内容で、まだ SQLite を作り直していない文書か
    fn is_stale(&self, doc_type: &DocumentType) -> bool {
        self.automerge_dir()
            .is_some_and(|dir| RebuildMark::new(dir, doc_type).is_set())
    }

    /// 作り直しの結果を記録する。作り直せたら `true`
    fn note(
        &self,
        report: &mut FolderSyncReport,
        doc_type: &DocumentType,
        rebuild: Rebuild,
    ) -> Result<bool, RepositoryError> {
        if rebuild == Rebuild::Interrupted {
            report.interrupted = true;
            return Ok(false);
        }
        RebuildMark::new(self.automerge_dir().ok_or_else(not_configured)?, doc_type).clear()?;
        Ok(rebuild == Rebuild::Done)
    }
}

pub(super) async fn project_owner(document: &Document) -> Result<Option<UserId>, RepositoryError> {
    let owner: Option<Option<UserId>> = document.load_data("owner_id").await?;
    Ok(owner.flatten())
}

#[async_trait]
impl FolderSyncPort for InfrastructureRepositories {
    async fn sync_folder(
        &self,
        request: &FolderSyncRequest,
    ) -> Result<FolderSyncReport, RepositoryError> {
        let documents = self
            .unified_manager
            .document_manager()
            .ok_or_else(not_configured)?
            .clone();
        // 書き出す前に、手元の書き込みを Automerge へ反映し終える
        self.apply_local_changes().await?;

        let folder = self.sync_folder_at(&request.folder);
        let present = folder.pull(&request.device_id)?;
        let device_dir = folder.device_dir(&request.device_id);
        let mut report = FolderSyncReport::default();

        // 渡す前に、相手や自分の他の端末が変更を確かめるのに要る起点を書く
        let (_, roots) = self.key_lists().await?;
        let mut people: HashSet<UserId> = HashSet::new();
        for project_id in &request.send_projects {
            let document = self.document(&DocumentType::Project(*project_id)).await?;
            self.publish_member_roots(&document, &roots, &request.user_id)
                .await?;
            if let Some(signing) = self.signing_state() {
                signing.ensure_adopted_by_owner(&document, &request.user_id);
            }
            if request.include_preferences {
                people.extend(project_owner(&document).await?);
                people.extend(read_members(&document).await?.iter().map(|m| m.user_id));
                people.extend(
                    read_signing_roots(&document)
                        .await?
                        .iter()
                        .map(|r| r.user_id),
                );
            }
        }
        people.remove(&request.user_id);
        people.retain(|user| roots.contains_key(user));
        if !people.is_empty() {
            let preferences = self
                .document(&DocumentType::Preferences(request.user_id))
                .await?;
            self.publish_roots(
                &preferences,
                people.iter().copied(),
                &roots,
                &request.user_id,
            )
            .await?;
        }

        let mut send: Vec<DocumentType> = request
            .send_projects
            .iter()
            .map(|id| DocumentType::Project(*id))
            .collect();
        send.push(DocumentType::Profile(request.user_id));
        if request.include_preferences {
            send.push(DocumentType::Preferences(request.user_id));
        }
        for doc_type in &send {
            if export_document(&documents, self.signing_state(), doc_type, &device_dir).await? {
                report.sent_documents += 1;
            }
        }

        for user in &people {
            // 他の人のプロフィールの写し。引き受けは本人の文書だけに書くので、署名の状態は渡さない
            let doc_type = DocumentType::Profile(*user);
            export_document(&documents, None, &doc_type, &members_dir(&device_dir)).await?;
        }

        folder.push(&request.device_id, &present)?;

        let peers = folder.peer_dirs(&request.device_id)?;
        if peers.is_empty() {
            return Ok(report);
        }
        self.import_peers(
            &Incoming {
                user_id: request.user_id,
                peers: &peers,
                loose: &HashMap::new(),
                include_preferences: request.include_preferences,
                member_profiles: &request.member_profiles,
                skip_projects: &request.skip_projects,
                receive_only: request.receive_only.as_ref(),
            },
            &mut report,
        )
        .await?;
        Ok(report)
    }

    fn folder_users(
        &self,
        folder: &Path,
        me: &DeviceId,
    ) -> Result<Vec<FolderUser>, RepositoryError> {
        let folder = self.sync_folder_at(folder);
        folder.pull(me)?;
        Ok(users_in_folder(&folder, me)?
            .into_iter()
            .filter_map(|user| {
                let root = KeyId::from_hex(user.signing_root.as_deref()?).ok()?;
                Some(FolderUser {
                    user_id: user.id,
                    display_name: user.display_name,
                    fingerprint: root.fingerprint(),
                })
            })
            .collect())
    }

    async fn adopt_folder_profile(
        &self,
        folder: &Path,
        me: &DeviceId,
        user_id: &UserId,
        expected_root: Option<&str>,
    ) -> Result<bool, RepositoryError> {
        let folder = self.sync_folder_at(folder);
        folder.pull(me)?;
        let peers = folder.peer_dirs(me)?;
        let filename = DocumentType::Profile(*user_id).filename();
        // 同期フォルダで見た起点を信用する（初回の信用）
        let Some(root) = peers.iter().find_map(|peer| {
            let bytes = std::fs::read(peer.join(&filename)).ok()?;
            users_in_profile(&bytes)
                .into_iter()
                .find(|user| user.id == *user_id)?
                .signing_root
        }) else {
            return Ok(false);
        };
        if expected_root.is_some_and(|expected| expected != root) {
            // フォルダの起点が、招待や依頼で知らされた起点と違う（なりすまし）
            return Ok(false);
        }
        self.import_profile(&peers, &[], user_id, &root).await
    }

    fn write_device_request(
        &self,
        folder: &Path,
        user_id: &UserId,
        device_id: &DeviceId,
        public_key: &str,
        device_name: &str,
    ) -> Result<(), RepositoryError> {
        self.sync_folder_at(folder).write_request(&DeviceRequest {
            v: 1,
            user_id: *user_id,
            device_id: *device_id,
            public_key: public_key.to_string(),
            device_name: device_name.to_string(),
        })
    }

    fn pending_devices(
        &self,
        folder: &Path,
        user_id: &UserId,
        root: &str,
        entries: &[String],
    ) -> Result<Vec<PendingDevice>, RepositoryError> {
        let Some(list) = evaluate_key_list(*user_id, root, entries) else {
            return Ok(Vec::new());
        };
        let Ok(root_id) = KeyId::from_hex(root) else {
            return Ok(Vec::new());
        };
        Ok(self
            .sync_folder_at(folder)
            .requests()?
            .into_iter()
            .filter(|request| request.user_id == *user_id)
            .filter_map(|request| {
                let bytes: [u8; 32] = hex::decode(&request.public_key).ok()?.try_into().ok()?;
                let public = PublicKey::from_bytes(&bytes).ok()?;
                if list.key(&public.key_id()).is_some() {
                    return None; // すでに承認済み
                }
                Some(PendingDevice {
                    device_id: request.device_id,
                    device_name: request.device_name,
                    confirmation_code: confirmation_code(&root_id, &public),
                    public_key: request.public_key,
                })
            })
            .collect())
    }

    fn remove_device_request(
        &self,
        folder: &Path,
        device_id: &DeviceId,
    ) -> Result<(), RepositoryError> {
        self.sync_folder_at(folder).remove_request(device_id)
    }

    fn write_member_request(
        &self,
        folder: &Path,
        request: &MemberRequest,
    ) -> Result<(), RepositoryError> {
        self.sync_folder_at(folder)
            .write_member_request(&MemberRequestFile {
                v: 1,
                project_id: request.project_id,
                user_id: request.user_id,
                display_name: request.display_name.clone(),
                root: request.root.clone(),
            })
    }

    fn member_requests(
        &self,
        folder: &Path,
        project_id: &ProjectId,
    ) -> Result<Vec<MemberRequest>, RepositoryError> {
        Ok(self
            .sync_folder_at(folder)
            .member_requests()?
            .into_iter()
            .filter(|request| request.project_id == *project_id)
            .map(|request| MemberRequest {
                project_id: request.project_id,
                user_id: request.user_id,
                display_name: request.display_name,
                root: request.root,
            })
            .collect())
    }

    fn remove_member_request(
        &self,
        folder: &Path,
        user_id: &UserId,
    ) -> Result<(), RepositoryError> {
        self.sync_folder_at(folder).remove_member_request(user_id)
    }

    async fn project_members(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<ProjectMember>, RepositoryError> {
        let documents = self
            .unified_manager
            .document_manager()
            .ok_or_else(not_configured)?;
        let document = documents
            .lock()
            .await
            .get_or_create(&DocumentType::Project(*project_id))
            .await?;
        Ok(read_members(&document)
            .await?
            .into_iter()
            .map(|member| ProjectMember {
                user_id: member.user_id,
                role: member.role,
                deleted: member.deleted,
            })
            .collect())
    }

    async fn set_project_member(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        role: Option<MemberRole>,
        author: &UserId,
    ) -> Result<(), RepositoryError> {
        let documents = self
            .unified_manager
            .document_manager()
            .ok_or_else(not_configured)?;
        let processor = self
            .unified_manager
            .automerge_sync()
            .ok_or_else(not_configured)?;
        // 手元の書き込みを先に反映し、この変更だけに署名する
        processor
            .flush_document(&project_document_key(project_id))
            .await?;
        let _pass = processor.hold().await;
        let document = documents
            .lock()
            .await
            .get_or_create(&DocumentType::Project(*project_id))
            .await?;
        let existing = read_members(&document)
            .await?
            .into_iter()
            .find(|member| member.user_id == *user_id);
        let now = Utc::now();
        let member = match (existing, role) {
            (Some(mut member), Some(role)) => {
                member.role = role;
                member.deleted = false;
                member.updated_at = now;
                member.updated_by = *author;
                member
            }
            (Some(member), None) if member.deleted => return Ok(()),
            (Some(mut member), None) => {
                member.deleted = true;
                member.updated_at = now;
                member.updated_by = *author;
                member
            }
            (None, Some(role)) => Member {
                id: MemberId::new(),
                user_id: *user_id,
                role,
                joined_at: now,
                updated_at: now,
                deleted: false,
                updated_by: *author,
            },
            (None, None) => return Ok(()),
        };
        let signing = self.signing_state();
        let before = signing.and_then(|signing| signing.before_apply(&document));
        write_member(&document, &member).await?;
        if let Some(signing) = signing {
            signing.after_apply(&document, before);
        }
        let (_, roots) = self.key_lists().await?;
        self.publish_member_roots(&document, &roots, author).await
    }

    fn folder_has_project(
        &self,
        folder: &Path,
        me: &DeviceId,
        project_id: &ProjectId,
    ) -> Result<bool, RepositoryError> {
        let folder = self.sync_folder_at(folder);
        folder.pull(me)?;
        let peers = folder.peer_dirs(me)?;
        Ok(peer_projects(&peers)?.contains(project_id))
    }

    async fn unsent_projects(
        &self,
        folder: &Path,
        device_id: &DeviceId,
        projects: &[ProjectId],
    ) -> Result<HashSet<ProjectId>, RepositoryError> {
        let documents = self
            .unified_manager
            .document_manager()
            .ok_or_else(not_configured)?;
        let processor = self
            .unified_manager
            .automerge_sync()
            .ok_or_else(not_configured)?;
        let folder = self.sync_folder_at(folder);
        let device_dir = folder.device_dir(device_id);
        let sent = folder.sent_files();
        let mut unsent = HashSet::new();
        for project_id in projects {
            let doc_type = DocumentType::Project(*project_id);
            let pending = processor
                .queue()
                .repository()
                .count_pending_for_document(&project_document_key(project_id))
                .await?;
            let mut local = {
                let mut manager = documents.lock().await;
                manager.get_or_create(&doc_type).await?.heads()
            };
            let mut exported = exported_heads(&device_dir, &doc_type).unwrap_or_default();
            local.sort();
            exported.sort();
            let is_waiting = sent
                .as_ref()
                .is_some_and(|sent| !sent.has(&heads_file(&device_dir, &doc_type)));
            if pending > 0 || local != exported || is_waiting {
                unsent.insert(*project_id);
            }
        }
        Ok(unsent)
    }

    fn quarantined(&self) -> Result<Vec<QuarantinedItem>, RepositoryError> {
        let Some(dir) = self.unified_manager.automerge_dir() else {
            return Ok(Vec::new());
        };
        Ok(Quarantine::list_all(dir)?
            .into_iter()
            .map(|entry| QuarantinedItem {
                document: entry.document,
                hash: entry.hash,
                reason: entry.reason,
            })
            .collect())
    }

    fn discard_quarantined(&self) -> Result<(), RepositoryError> {
        match self.unified_manager.automerge_dir() {
            Some(dir) => {
                // サーバの荷は 1 度しか受け取らないので、破棄した文書の分をもう一度受け取らせる
                let documents = Quarantine::list_all(dir)?
                    .into_iter()
                    .map(|entry| entry.document)
                    .collect();
                super::server_sync::forget_received(dir, &documents)?;
                Quarantine::discard_all(dir)
            }
            None => Ok(()),
        }
    }
}

/// テスト用: 同期フォルダを持たない
#[cfg(test)]
#[async_trait]
impl FolderSyncPort for super::mock::MockInfrastructureRepositories {
    async fn sync_folder(
        &self,
        _request: &FolderSyncRequest,
    ) -> Result<FolderSyncReport, RepositoryError> {
        Err(not_configured())
    }

    fn folder_users(
        &self,
        _folder: &Path,
        _me: &DeviceId,
    ) -> Result<Vec<FolderUser>, RepositoryError> {
        Ok(Vec::new())
    }

    async fn adopt_folder_profile(
        &self,
        _folder: &Path,
        _me: &DeviceId,
        _user_id: &UserId,
        _expected_root: Option<&str>,
    ) -> Result<bool, RepositoryError> {
        Ok(false)
    }

    fn write_member_request(
        &self,
        _folder: &Path,
        _request: &MemberRequest,
    ) -> Result<(), RepositoryError> {
        Err(not_configured())
    }

    fn member_requests(
        &self,
        _folder: &Path,
        _project_id: &ProjectId,
    ) -> Result<Vec<MemberRequest>, RepositoryError> {
        Ok(Vec::new())
    }

    fn remove_member_request(
        &self,
        _folder: &Path,
        _user_id: &UserId,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }

    async fn project_members(
        &self,
        _project_id: &ProjectId,
    ) -> Result<Vec<ProjectMember>, RepositoryError> {
        Ok(Vec::new())
    }

    async fn set_project_member(
        &self,
        _project_id: &ProjectId,
        _user_id: &UserId,
        _role: Option<MemberRole>,
        _author: &UserId,
    ) -> Result<(), RepositoryError> {
        Err(not_configured())
    }

    fn folder_has_project(
        &self,
        _folder: &Path,
        _me: &DeviceId,
        _project_id: &ProjectId,
    ) -> Result<bool, RepositoryError> {
        Ok(false)
    }

    async fn unsent_projects(
        &self,
        _folder: &Path,
        _device_id: &DeviceId,
        _projects: &[ProjectId],
    ) -> Result<HashSet<ProjectId>, RepositoryError> {
        Ok(HashSet::new())
    }

    fn write_device_request(
        &self,
        _folder: &Path,
        _user_id: &UserId,
        _device_id: &DeviceId,
        _public_key: &str,
        _device_name: &str,
    ) -> Result<(), RepositoryError> {
        Err(not_configured())
    }

    fn pending_devices(
        &self,
        _folder: &Path,
        _user_id: &UserId,
        _root: &str,
        _entries: &[String],
    ) -> Result<Vec<PendingDevice>, RepositoryError> {
        Ok(Vec::new())
    }

    fn remove_device_request(
        &self,
        _folder: &Path,
        _device_id: &DeviceId,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }

    fn quarantined(&self) -> Result<Vec<QuarantinedItem>, RepositoryError> {
        Ok(Vec::new())
    }

    fn discard_quarantined(&self) -> Result<(), RepositoryError> {
        Ok(())
    }
}
