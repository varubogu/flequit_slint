//! 1 回の同期: 受け取り、確かめて取り込み、足りない荷とアクセスの一覧を送る
//!
//! 送るものは文書とサーバの差だけから決める。途中で失敗しても、次の同期が続きを行う。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use flequit_core::ports::server_sync::{ServerIdentity, ServerSyncError, ServerSyncReport};
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::infrastructure::server_spaces::{JoinStage, ServerSpace};
use flequit_infrastructure_automerge::infrastructure::signing_roots::read_signing_roots;
use flequit_infrastructure_automerge::infrastructure::task_projects::member::read_members;
use flequit_infrastructure_automerge::signatures::{
    ChangeHash, KeyEntry, KeyId, KeyList, KeyRole, SignedDocumentId,
};
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_sync::api::{Keys, PushItems, PushResult, SpaceSummary, SyncStatus};
use flequit_sync::{
    AccessList, AccessListDraft, AccessMember, ContentMode, DocumentKind, KeyRing, Principal,
};
use flequit_types::errors::repository_error::RepositoryError;

use super::incoming::Received;
use super::keys::{is_signed_by_valid_device, is_trusted};
use super::outgoing::{self, Missing};
use super::state::{self, ServerState, SpaceState};
use super::{clear_dir, is_owned, signed_id, to_values};
use crate::folder_sync::{Quarantine, evaluate_key_list};
use crate::infrastructure_repositories::InfrastructureRepositories;
use crate::infrastructure_repositories::folder_sync::{Incoming, project_owner};

/// 1 度の同期で繰り返す回数の上限。置き場を作った後、別の端末に先を越された後、受け取ったもので
/// 新しい人や置き場を知った後に、もう 1 度行う
pub(super) const MAX_ROUNDS: usize = 5;

/// だれとして、何を同期するか
pub(super) struct Run<'a, S> {
    pub identity: &'a ServerIdentity,
    pub me: Principal,
    pub skip: &'a HashSet<ProjectId>,
    pub store: &'a S,
}

/// 同期する置き場 1 つ
struct Target {
    space: SpaceSummary,
    doc_type: DocumentType,
    access: AccessList,
    /// 封をする置き場の鍵
    ring: Option<KeyRing>,
}

impl Target {
    fn is_owned(&self) -> bool {
        is_owned(&self.space)
    }
}

/// 置き場を同期してよいか
enum Recognized {
    Yes(DocumentType),
    /// 自分の置き場だが、どのプロジェクトかは中身を見ないと分からない
    OwnProject,
    /// まだ起点を知らない人のプロフィール
    ProfileOf(UserId),
    /// 自分が載せたのでも、参加を頼んだのでもない
    No,
}

/// 置き場を見分けるのに使う、手元で知っていること
struct Knowledge {
    /// 署名の文書 ID から引く、知っている文書
    documents: HashMap<String, DocumentType>,
    /// 参加を頼んだ置き場
    asked: Vec<ServerSpace>,
    /// 手元にプロフィールのある人の鍵の一覧
    people: Vec<KeyList>,
    /// 信用できる起点。プロフィールがまだ無い人の分も含む
    roots: HashMap<UserId, String>,
    my_keys: KeyList,
}

/// 一覧に、`keys` の端末鍵の正しい署名があるか
fn is_signed_by(list: &AccessList, keys: &KeyList) -> bool {
    keys.key(&list.key)
        .is_some_and(|key| key.role == KeyRole::Device && list.verify(&key.public_key))
}

fn parse_principal(user: UserId, root: &str) -> Option<Principal> {
    Some(Principal {
        user,
        root: KeyId::from_hex(root).ok()?,
    })
}

impl InfrastructureRepositories {
    /// 同期を 1 回行う。続けてもう 1 度行うべきなら `true`
    pub(super) async fn sync_round<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        report: &mut ServerSyncReport,
    ) -> Result<bool, ServerSyncError> {
        let connection = &run.identity.connection;
        let dir = self.server_dir()?;
        self.content_of(connection).await?;
        let status = self.space_status(connection, run.store).await?;
        let mut state = load_state(&dir, run, &status)?;
        state.note_modes(status.content, status.target);
        state.save(&dir, &connection.device_id)?;
        let mut spaces = status.spaces;
        // 同じ文書の置き場がいくつか見えたら、今まで使っていたものを選ぶ
        spaces.sort_by_key(|space| !state.spaces.contains_key(&space.space_id.0));

        let mut known = self.knowledge(run, &state).await?;
        let peer = state::incoming_dir(&dir, &connection.device_id);
        clear_dir(&peer)?;
        std::fs::create_dir_all(&peer).map_err(|e| RepositoryError::IOError(e.to_string()))?;
        let mut loose = HashMap::new();
        let mut targets: Vec<Target> = Vec::new();
        let mut unknown_people = Vec::new();
        let mut has_asked_for_keys = false;
        let mut locked = HashSet::new();
        for space in &spaces {
            if targets.iter().any(|target| target.space.doc == space.doc) {
                continue;
            }
            let Some(access) = self.latest_access(run, space, &state).await? else {
                continue;
            };
            if is_owned(space) && !is_signed_by(&access, &known.my_keys) && !has_asked_for_keys {
                // 承認されたばかりの別の端末の鍵かもしれない
                has_asked_for_keys = true;
                known.my_keys = self.my_keys_with_server(run).await?;
            }
            let recognized = self.recognize(space, &access, &known, &state).await?;
            let doc_type = match recognized {
                Recognized::Yes(doc_type) => Some(doc_type),
                Recognized::OwnProject => None,
                Recognized::ProfileOf(user) => {
                    unknown_people.push(user);
                    continue;
                }
                Recognized::No => continue,
            };
            if let Some(DocumentType::Project(id)) = &doc_type
                && run.skip.contains(id)
            {
                // 載っていることは画面に出す
                state
                    .spaces
                    .entry(space.space_id.0)
                    .or_insert_with(|| SpaceState::new(&DocumentType::Project(*id)));
                continue;
            }
            let mut ring = None;
            let may_follow = self.may_follow(run, &access, &known, &state).await?;
            let is_open = match may_follow {
                false => false,
                true => match &access.access.key_epoch {
                    None => true,
                    Some(epoch) => {
                        let opened = self
                            .open_keys(run.identity, space.space_id, epoch, run.store)
                            .await;
                        ring = match opened {
                            Err(ServerSyncError::NotThere(_)) => None,
                            other => other?,
                        };
                        ring.is_some()
                    }
                },
            };
            if !is_open {
                // 鍵か、所有者の新しい署名が届くのを待つ
                tracing::info!(space = %space.space_id.0, "cannot open a space yet");
                locked.insert(space.doc.clone());
                continue;
            }
            match self
                .collect(
                    run,
                    space,
                    doc_type.as_ref(),
                    ring.as_ref(),
                    &mut state,
                    &peer,
                )
                .await
            {
                Ok(Some((doc_type, changes))) => {
                    loose.insert(doc_type, changes);
                }
                Ok(None) => {}
                // 尋ねた後で消されたか、外された
                Err(ServerSyncError::NotThere(_)) => continue,
                Err(ServerSyncError::Outdated) => {
                    clear_dir(&peer)?;
                    return Ok(true);
                }
                Err(error) => return Err(error),
            }
            if let Some(space_state) = state.spaces.get_mut(&space.space_id.0)
                && let Some(doc_type) = space_state.doc_type()
            {
                space_state.access = Some(access.to_json());
                targets.push(Target {
                    space: space.clone(),
                    doc_type,
                    access,
                    ring,
                });
            }
        }
        report.is_waiting_for_keys = !locked.is_empty();
        if self.ensure_own_spaces(run, &targets, &locked).await? {
            clear_dir(&peer)?;
            return Ok(true);
        }

        let applied_before = report.received.applied_changes;
        let imported = self.import(run, &peer, &loose, &known, report).await;
        clear_dir(&peer)?;
        imported?;

        let on_server: HashSet<_> = spaces.iter().map(|space| space.space_id.0).collect();
        self.note_joined(run, &on_server).await?;
        let shared: Vec<_> = targets
            .iter()
            .filter(|target| !target.is_owned())
            .filter_map(|target| {
                let project = target.doc_type.project_id()?;
                Some((target.space.space_id.0, project, target.access.access.owner))
            })
            .collect();
        self.note_shared(&run.me.user, &shared).await?;
        self.vouch_for_people(run, &targets).await?;
        // 受け取った位置は、取り込みが済んでから書く。文書の保存は裏で行われるので、先頭も控えて
        // 次の同期で確かめる
        for target in &targets {
            let heads = self.document(&target.doc_type).await?.heads();
            if let Some(space) = state.spaces.get_mut(&target.space.space_id.0)
                && !space.has_sent(heads.clone())
            {
                space.set_heads(heads);
                space.is_sent = false;
            }
        }
        state.save(&dir, &connection.device_id)?;

        let before = known;
        let known = self.knowledge(run, &state).await?;
        let my_keys = before.my_keys;
        // 承認や役割の変更と一緒に届いた変更は、それを取り込んだ後に確かめ直すと通る
        let has_held_back = report.received.quarantined_changes > 0
            && report.received.applied_changes > applied_before;
        let mut is_again_needed = has_held_back
            || unknown_people
                .iter()
                .any(|user| known.roots.contains_key(user))
            || known.asked.iter().any(|entry| {
                entry.stage != JoinStage::Left
                    && on_server.contains(&entry.space_id)
                    && !before
                        .asked
                        .iter()
                        .any(|old| old.space_id == entry.space_id && old.stage != JoinStage::Left)
            });
        let viewers = self.profile_viewers(run, &targets, &known).await?;
        for target in &targets {
            let settled = self
                .settle(run, target, &viewers, &known, &my_keys, &mut state, report)
                .await;
            state.save(&dir, &connection.device_id)?;
            match settled {
                Ok(is_changed) => {
                    is_again_needed |= is_changed;
                    self.take_part_in_change(run, target, &mut state).await?;
                    state.save(&dir, &connection.device_id)?;
                }
                Err(ServerSyncError::Outdated) => is_again_needed = true,
                Err(ServerSyncError::NotThere(what)) => {
                    tracing::info!(document = %target.doc_type.filename(), %what, "a space is gone");
                }
                Err(error) => return Err(error),
            }
        }
        Ok(is_again_needed)
    }

    /// 方式の変更のためにサーバが頼んでいることがあれば行う
    async fn take_part_in_change<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        target: &Target,
        state: &mut ServerState,
    ) -> Result<(), ServerSyncError> {
        let may_reveal = state.may_reveal();
        let Some(need) = target.space.change else {
            return Ok(());
        };
        let Some(space) = state.spaces.get_mut(&target.space.space_id.0) else {
            return Ok(());
        };
        let Some(access) = space.access() else {
            return Ok(());
        };
        if let Some(renewed) = self.answer_change(run, need, &access, may_reveal).await? {
            space.access = Some(renewed.to_json());
        }
        Ok(())
    }

    async fn knowledge<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        state: &ServerState,
    ) -> Result<Knowledge, RepositoryError> {
        let me = run.identity.user_id;
        let asked = self.asked_spaces(&me).await?;
        let mut documents = vec![DocumentType::Profile(me), DocumentType::Preferences(me)];
        documents.extend(state.spaces.values().filter_map(SpaceState::doc_type));
        let projects = self.projects.find_all().await?;
        documents.extend(
            projects
                .iter()
                .map(|project| project.id)
                .chain(asked.iter().map(|entry| entry.project_id))
                .map(DocumentType::Project),
        );

        let (people, known) = self.key_lists().await?;
        let mut roots = HashMap::new();
        let mut vouching = vec![DocumentType::Preferences(me)];
        vouching.extend(
            state
                .spaces
                .values()
                .filter_map(SpaceState::doc_type)
                .filter(|doc_type| matches!(doc_type, DocumentType::Project(_))),
        );
        for doc_type in vouching {
            let document = self.document(&doc_type).await?;
            for entry in read_signing_roots(&document).await? {
                roots.entry(entry.user_id).or_insert(entry.root);
            }
        }
        // 1 度知った起点は置き換えない
        roots.extend(known);

        let my_keys = people
            .iter()
            .find(|keys| keys.user == me && keys.root == run.me.root)
            .cloned()
            .unwrap_or_else(|| KeyList::evaluate(me, run.me.root, &[]));
        Ok(Knowledge {
            documents: documents
                .into_iter()
                .map(|doc_type| (signed_id(&doc_type).to_hex(), doc_type))
                .collect(),
            asked,
            people,
            roots,
            my_keys,
        })
    }

    async fn my_keys_with_server<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
    ) -> Result<KeyList, ServerSyncError> {
        use flequit_core::ports::server_sync::ServerSyncPort;

        let me = run.identity.user_id;
        let mut entries = self.server_keys(run.identity, run.store).await?;
        if let Some(user) = self.users.find_by_id(&me).await? {
            entries.extend(user.signing_keys);
        }
        Ok(evaluate_key_list(me, &run.identity.root, &entries)
            .unwrap_or_else(|| KeyList::evaluate(me, run.me.root, &[])))
    }

    /// サーバの言う置き場を、同期してよいか
    ///
    /// だれでも、ほかの人の文書の ID で置き場を作り、相手を載せたり所有者にしたりできる。中身は取り込むときに
    /// 確かめるが、そこへ手元の変更を送ると、その人に見せてしまう。
    async fn recognize(
        &self,
        space: &SpaceSummary,
        access: &AccessList,
        known: &Knowledge,
        state: &ServerState,
    ) -> Result<Recognized, RepositoryError> {
        let owner = access.access.owner;
        let is_used = state.spaces.contains_key(&space.space_id.0);
        let is_mine = is_signed_by(access, &known.my_keys);
        let document = known.documents.get(&space.doc);
        Ok(match space.kind {
            DocumentKind::Profile if !is_owned(space) => {
                let doc_type = DocumentType::Profile(owner.user);
                if signed_id(&doc_type).to_hex() != space.doc {
                    return Ok(Recognized::No);
                }
                match known.roots.get(&owner.user) {
                    Some(root) if *root == owner.root.to_hex() => Recognized::Yes(doc_type),
                    Some(_) => Recognized::No,
                    None => Recognized::ProfileOf(owner.user),
                }
            }
            DocumentKind::Profile | DocumentKind::Preferences => match document {
                Some(doc_type) if is_owned(space) && (is_used || is_mine) => {
                    Recognized::Yes(doc_type.clone())
                }
                _ => Recognized::No,
            },
            DocumentKind::Project => {
                let asked = known
                    .asked
                    .iter()
                    .find(|entry| entry.space_id == space.space_id.0);
                if asked.is_some_and(|entry| entry.stage == JoinStage::Left) {
                    return Ok(Recognized::No);
                }
                let Some(doc_type) = document else {
                    return Ok(match is_mine {
                        true => Recognized::OwnProject,
                        false => Recognized::No,
                    });
                };
                let is_asked =
                    asked.is_some_and(|entry| DocumentType::Project(entry.project_id) == *doc_type);
                if is_used
                    || is_mine
                    || is_asked
                    || self.is_of_owner(access, doc_type, known).await?
                {
                    Recognized::Yes(doc_type.clone())
                } else {
                    Recognized::No
                }
            }
        })
    }

    /// 手元にあるプロジェクトの所有者が、署名して自分を載せた一覧か（共有フォルダで受け取っていて、
    /// 後から所有者がサーバへ載せた）
    async fn is_of_owner(
        &self,
        access: &AccessList,
        doc_type: &DocumentType,
        known: &Knowledge,
    ) -> Result<bool, RepositoryError> {
        let owner = access.access.owner;
        Ok(owner.user != known.my_keys.user
            && project_owner(&self.document(doc_type).await?).await? == Some(owner.user)
            && known.people.iter().any(|keys| {
                keys.user == owner.user && keys.root == owner.root && is_signed_by(access, keys)
            }))
    }

    /// サーバの言う連番のアクセスの一覧。見られなくなっていれば `None`
    ///
    /// 荷を受け取った時点より新しい一覧に続けて書くと、受け取っていないメンバーの変更を取り消してしまう。
    async fn latest_access<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        space: &SpaceSummary,
        state: &ServerState,
    ) -> Result<Option<AccessList>, ServerSyncError> {
        if let Some(access) = state
            .spaces
            .get(&space.space_id.0)
            .and_then(SpaceState::access)
            && access.seq == space.access_seq
        {
            return Ok(Some(access));
        }
        let list = self
            .current_list(&run.identity.connection, space, run.store)
            .await?;
        Ok(list.filter(|list| (list.access.owner == run.me) == is_owned(space)))
    }

    /// 一覧の示す方式と鍵に従ってよいか
    ///
    /// 前に確かめたものと同じか、所有者の署名があるときだけ従う。サーバが作った一覧を信じると、封をしない中身や、
    /// サーバの知っている鍵で封をした中身を送ってしまう。中身を見せない方式だったなら、`readable` の一覧には、
    /// 所有者の失効していない鍵の署名か、（自分の置き場なら）自分の同意を求める。
    async fn may_follow<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        access: &AccessList,
        known: &Knowledge,
        state: &ServerState,
    ) -> Result<bool, ServerSyncError> {
        let before = state
            .spaces
            .get(&access.access.space.0)
            .and_then(SpaceState::access);
        if let Some(before) = &before {
            let (old, new) = (&before.access, &access.access);
            if (old.content, old.key_epoch) == (new.content, new.key_epoch) {
                return Ok(true);
            }
            // 前の方式の一覧をもう一度見せて、戻させることはできない
            if access.seq <= before.seq {
                return Ok(false);
            }
            // 外された人も知っている、前の世代の鍵には戻らない
            if let (Some(old), Some(new)) = (&old.key_epoch, &new.key_epoch)
                && new.epoch <= old.epoch
            {
                return Ok(false);
            }
        }
        let owner = access.access.owner;
        let is_opening_up = access.access.content == ContentMode::Readable && !state.may_reveal();
        let is_trusted = match is_opening_up {
            true => is_signed_by_valid_device,
            false => is_trusted,
        };
        if owner == run.me && before.is_none() && !is_opening_up {
            // 前の所有者の署名のままかもしれない。読むだけにし、送る前に自分の鍵で作り直す（`settle`）
            return Ok(true);
        }
        let is_known_owner = owner == run.me
            || known
                .roots
                .get(&owner.user)
                .is_some_and(|root| *root == owner.root.to_hex());
        if !is_known_owner {
            return Ok(false);
        }
        let is_signed = known.people.iter().chain([&known.my_keys]).any(|keys| {
            keys.user == owner.user && keys.root == owner.root && is_trusted(access, keys)
        });
        if is_signed {
            return Ok(true);
        }
        let keys = self.key_list_of(run.identity, &owner, run.store).await?;
        Ok(is_trusted(access, &keys))
    }

    /// プロフィールと個人設定の置き場を、無ければ作る。作ったら `true`
    async fn ensure_own_spaces<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        targets: &[Target],
        locked: &HashSet<String>,
    ) -> Result<bool, ServerSyncError> {
        let me = run.identity.user_id;
        let mut has_created = false;
        for (doc_type, kind) in [
            (DocumentType::Profile(me), DocumentKind::Profile),
            (DocumentType::Preferences(me), DocumentKind::Preferences),
        ] {
            // 鍵を待っているだけの置き場は、すでにある
            let is_there = targets.iter().any(|target| target.doc_type == doc_type)
                || locked.contains(&signed_id(&doc_type).to_hex());
            if !is_there {
                self.open_space(run.identity, &doc_type, kind, run.store)
                    .await?;
                has_created = true;
            }
        }
        Ok(has_created)
    }

    /// 受け取った荷を `peer` に並べる。取り込むものが無ければ `None`
    async fn collect<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        space: &SpaceSummary,
        known: Option<&DocumentType>,
        ring: Option<&KeyRing>,
        state: &mut ServerState,
        peer: &Path,
    ) -> Result<Option<(DocumentType, Vec<Vec<u8>>)>, ServerSyncError> {
        let connection = &run.identity.connection;
        let dir = self.server_dir()?;
        let doc = SignedDocumentId::from_hex(&space.doc)
            .map_err(|e| ServerSyncError::Refused(e.to_string()))?;
        if let (Some(doc_type), Some(space_state)) =
            (known, state.spaces.get_mut(&space.space_id.0))
        {
            // サーバが前の状態に戻ったか、手元の文書が前の状態に戻った
            if space.last_seq < space_state.received
                || !self
                    .document(doc_type)
                    .await?
                    .has_changes(&space_state.heads())
            {
                space_state.received = 0;
                space_state.is_sent = false;
            }
        }
        let after = state
            .spaces
            .get(&space.space_id.0)
            .map_or(0, |space| space.received);
        let mut received = if space.last_seq > after {
            self.receive(connection, space, doc, after, ring, run.store)
                .await?
        } else {
            Received::after(after)
        };
        let doc_type = match known {
            Some(doc_type) => doc_type.clone(),
            None => match received.project_id(doc) {
                Some(id) if run.skip.contains(&id) => return Ok(None),
                Some(id) => DocumentType::Project(id),
                // 送っている途中か、読めない中身。次の同期でまた見る
                None => return Ok(None),
            },
        };
        if after > 0 && received.has_gap(&dir, &doc_type)? {
            received = self
                .receive(connection, space, doc, 0, ring, run.store)
                .await?;
        }
        state
            .spaces
            .entry(space.space_id.0)
            .or_insert_with(|| SpaceState::new(&doc_type))
            .received = received.last;
        // 隔離している変更は、荷が届いていなくても確かめ直す（鍵の承認が後から届くため）
        let is_waiting = !Quarantine::for_document(&dir, &doc_type.filename())
            .changes()?
            .is_empty();
        if received.last == after && !is_waiting {
            return Ok(None);
        }
        let document = self.document(&doc_type).await?;
        received.write(&document, &dir, peer)?;
        Ok(Some((doc_type, received.changes)))
    }

    /// `peer` に並べた荷を確かめて取り込む
    async fn import<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        peer: &Path,
        loose: &HashMap<DocumentType, Vec<Vec<u8>>>,
        known: &Knowledge,
        report: &mut ServerSyncReport,
    ) -> Result<(), RepositoryError> {
        let me = run.identity.user_id;
        let peers = [peer.to_path_buf()];
        // 初めて見るプロフィール。起点は招待コードか、確かめ終えた文書で知ったもの
        let (_, has_profile) = self.key_lists().await?;
        for (doc_type, changes) in loose {
            if let DocumentType::Profile(user) = doc_type
                && !has_profile.contains_key(user)
                && let Some(root) = known.roots.get(user)
            {
                self.import_profile(&peers, changes, user, root).await?;
            }
        }
        let (_, people) = self.key_lists().await?;
        let mut member_profiles: Vec<UserId> =
            people.into_keys().filter(|user| *user != me).collect();
        member_profiles.sort();
        // 隔離している数は、繰り返しても足さない
        report.received.quarantined_changes = 0;
        self.import_peers(
            &Incoming {
                user_id: me,
                peers: &peers,
                loose,
                include_preferences: true,
                member_profiles: &member_profiles,
                skip_projects: run.skip,
                receive_only: None,
            },
            &mut report.received,
        )
        .await
    }

    /// 共有している相手の起点を文書に書く。所有者はプロジェクトに（メンバーどうしのため）、
    /// だれもが個人設定に（自分のほかの端末のため）
    async fn vouch_for_people<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        targets: &[Target],
    ) -> Result<(), RepositoryError> {
        let me = run.identity.user_id;
        let (_, roots) = self.key_lists().await?;
        let mut people = HashSet::new();
        for target in targets {
            if !matches!(target.doc_type, DocumentType::Project(_)) {
                continue;
            }
            let document = self.document(&target.doc_type).await?;
            self.publish_member_roots(&document, &roots, &me).await?;
            people.extend(project_owner(&document).await?);
            people.extend(read_members(&document).await?.iter().map(|m| m.user_id));
        }
        people.remove(&me);
        if people.is_empty() {
            return Ok(());
        }
        let preferences = self.document(&DocumentType::Preferences(me)).await?;
        self.publish_roots(&preferences, people, &roots, &me).await
    }

    /// 自分のプロフィールを見せる相手: プロジェクトを共有している人と、参加を頼んでいる所有者
    async fn profile_viewers<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        targets: &[Target],
        known: &Knowledge,
    ) -> Result<Vec<Principal>, RepositoryError> {
        let me = run.identity.user_id;
        let mut viewers = HashSet::new();
        for target in targets {
            if !matches!(target.doc_type, DocumentType::Project(_)) {
                continue;
            }
            let document = self.document(&target.doc_type).await?;
            let mut people: Vec<UserId> = read_members(&document)
                .await?
                .into_iter()
                .filter(|member| !member.deleted)
                .map(|member| member.user_id)
                .collect();
            people.extend(project_owner(&document).await?);
            if people.contains(&me) {
                viewers.extend(
                    people
                        .iter()
                        .filter_map(|user| parse_principal(*user, known.roots.get(user)?)),
                );
            }
        }
        for entry in &known.asked {
            // 届くまでは、承認する所有者に見せておく
            let is_awaited = match entry.stage {
                JoinStage::Waiting => true,
                JoinStage::Joined => self
                    .document(&DocumentType::Project(entry.project_id))
                    .await?
                    .heads()
                    .is_empty(),
                JoinStage::Left => false,
            };
            if is_awaited {
                viewers.extend(parse_principal(entry.owner_id, &entry.owner_root));
            }
        }
        viewers.remove(&run.me);
        let mut viewers: Vec<Principal> = viewers.into_iter().collect();
        viewers.sort();
        Ok(viewers)
    }

    /// 置き場 1 つを、手元の文書に合わせる。受け取り直すべきなら `true`
    #[allow(clippy::too_many_arguments)]
    async fn settle<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        target: &Target,
        viewers: &[Principal],
        known: &Knowledge,
        my_keys: &KeyList,
        state: &mut ServerState,
        report: &mut ServerSyncReport,
    ) -> Result<bool, ServerSyncError> {
        if !target.is_owned() {
            return self
                .settle_as_member(run, target, known, state, report)
                .await;
        }
        let wanted = self.wanted_access(run, target, viewers, known).await?;
        let mut access = target.access.clone();
        let mut ring = target.ring.clone();
        let is_handed = !is_trusted(&access, my_keys);
        if is_handed {
            // 引き継いだか、署名した端末を失効させた。前の所有者の一覧に余計な人がいても見せないよう、送る前に作り直す
            let Some(wanted) = wanted.as_ref().filter(|wanted| wanted.owner == run.me) else {
                return Ok(false);
            };
            (access, ring) = self
                .put_access(run.identity, &access, true, wanted.clone(), ring, run.store)
                .await?;
        }
        self.send(run, target, ring.as_ref(), None, known, state, report)
            .await?;
        // 文書の変更の後に一覧を送る。間で失敗したら、次の同期で違いに気付いて送る
        if let Some(wanted) = wanted
            && !is_handed
            && (wanted != access.access || target.space.are_keys_due)
        {
            (access, _) = self
                .put_access(run.identity, &access, false, wanted, ring, run.store)
                .await?;
        }
        if let Some(space) = state.spaces.get_mut(&target.space.space_id.0) {
            space.access = Some(access.to_json());
        }
        Ok(false)
    }

    /// 文書から決まる、所有している置き場のアクセスの一覧。まだ決められなければ `None`
    async fn wanted_access<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        target: &Target,
        viewers: &[Principal],
        known: &Knowledge,
    ) -> Result<Option<AccessListDraft>, RepositoryError> {
        let current = &target.access.access;
        let mut owner = run.me;
        let mut members = Vec::new();
        match &target.doc_type {
            DocumentType::Profile(_) => {
                members.extend(viewers.iter().map(|principal| AccessMember {
                    principal: *principal,
                    role: MemberRole::Viewer,
                }));
            }
            DocumentType::Project(_) => {
                let document = self.document(&target.doc_type).await?;
                let Some(owner_id) = project_owner(&document).await? else {
                    return Ok(None);
                };
                let find = |user: &UserId| {
                    known
                        .roots
                        .get(user)
                        .and_then(|root| parse_principal(*user, root))
                };
                if owner_id != run.identity.user_id {
                    let Some(next) = find(&owner_id) else {
                        return Ok(None);
                    };
                    owner = next;
                }
                for member in read_members(&document).await? {
                    if member.deleted || member.user_id == owner_id {
                        continue;
                    }
                    let Some(principal) = find(&member.user_id) else {
                        tracing::warn!(user = %member.user_id, "a member has no known keys and cannot use the server");
                        continue;
                    };
                    members.push(AccessMember {
                        principal,
                        // 所有者は 1 人だけ
                        role: match member.role {
                            MemberRole::Owner => MemberRole::Editor,
                            role => role,
                        },
                    });
                }
            }
            _ => {}
        }
        members.sort_by_key(|member| member.principal);
        members.dedup_by_key(|member| member.principal);
        Ok(Some(AccessListDraft {
            owner,
            members,
            ..current.clone()
        }))
    }

    /// 招かれた置き場。書ける役割なら自分の変更を送り、文書で退出していればサーバにも退出を伝える
    async fn settle_as_member<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        target: &Target,
        known: &Knowledge,
        state: &mut ServerState,
        report: &mut ServerSyncReport,
    ) -> Result<bool, ServerSyncError> {
        let me = run.identity.user_id;
        let document = self.document(&target.doc_type).await?;
        if target.space.are_keys_due
            && let Some(ring) = &target.ring
        {
            self.share_with_own_devices(run.identity, target.space.space_id, ring, run.store)
                .await?;
        }
        if matches!(target.doc_type, DocumentType::Project(_)) {
            let has_left = read_members(&document)
                .await?
                .iter()
                .any(|member| member.user_id == me && member.deleted);
            if has_left {
                return self.leave(run, target, known, state).await;
            }
            let may_write =
                MemberRole::parse(&target.space.role).is_some_and(MemberRole::can_edit_tasks);
            if may_write {
                let ring = target.ring.as_ref();
                self.send(run, target, ring, Some(&me), known, state, report)
                    .await?;
                return Ok(false);
            }
        }
        mark_sent(state, target, document.heads());
        Ok(false)
    }

    /// 退出を伝える。所有者に外されたのを受け取っただけなら、送るものが無いので何もしない
    async fn leave<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        target: &Target,
        known: &Knowledge,
        state: &mut ServerState,
    ) -> Result<bool, ServerSyncError> {
        let missing = self
            .missing(target, Some(&run.identity.user_id), known)
            .await?;
        if missing.items.is_empty() {
            return Ok(false);
        }
        let space = target.space.space_id;
        let items = outgoing::to_wire(missing.items, target.ring.as_ref());
        self.server_sessions
            .call(&run.identity.connection, run.store, |client, token| {
                let items = items.clone();
                async move { client.leave(&token, space, PushItems { items }).await }
            })
            .await
            .map_err(|error| match error {
                // 方式が変わった。次の周で、新しい一覧に合わせて送り直す
                ServerSyncError::ContentChanged => ServerSyncError::Outdated,
                error => error,
            })?;
        state.spaces.remove(&space.0);
        self.set_join_stage(&run.identity.user_id, &space.0, JoinStage::Left)
            .await?;
        // 個人設定に書いたことと、プロフィールを見せる相手が変わったことを送る
        Ok(true)
    }

    async fn missing(
        &self,
        target: &Target,
        only: Option<&UserId>,
        known: &Knowledge,
    ) -> Result<Missing, RepositoryError> {
        outgoing::missing_items(
            &self.document(&target.doc_type).await?,
            &self.server_dir()?,
            &known.people,
            only,
            &target.space.record_seqs,
        )
    }

    /// サーバに無い荷を送る。`only` が無ければ（所有者）、ほかの人が署名した荷も送る
    #[allow(clippy::too_many_arguments)]
    async fn send<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        target: &Target,
        ring: Option<&KeyRing>,
        only: Option<&UserId>,
        known: &Knowledge,
        state: &mut ServerState,
        report: &mut ServerSyncReport,
    ) -> Result<(), ServerSyncError> {
        let me = run.identity.user_id;
        let document = self.document(&target.doc_type).await?;
        let heads = document.heads();
        let is_sent = state
            .spaces
            .get(&target.space.space_id.0)
            .is_none_or(|space| space.has_sent(heads.clone()));
        if heads.is_empty() || is_sent {
            return Ok(());
        }
        let Some(signing) = self.signing_state().filter(|state| state.key().is_some()) else {
            return Ok(());
        };
        if only.is_none() {
            signing.ensure_adopted(&document);
            signing.ensure_adopted_by_owner(&document, &me);
        }
        let missing = self.missing(target, only, known).await?;
        for signer in missing.signers.iter().filter(|signer| **signer != me) {
            self.introduce(run, signer).await?;
        }
        let mut has_refused = false;
        for batch in outgoing::batches(outgoing::to_wire(missing.items, ring)) {
            let space = target.space.space_id;
            let results = self
                .server_sessions
                .call(&run.identity.connection, run.store, |client, token| {
                    let items = batch.clone();
                    async move { client.push(&token, space, PushItems { items }).await }
                })
                .await?
                .results;
            for result in results {
                match result {
                    PushResult::Stored(_) => report.sent_items += 1,
                    // 送る間に鍵の世代か方式が変わった。新しい一覧に合わせて、同じ記録の荷を送り直す
                    PushResult::Rejected(reason)
                        if reason == "old_key" || reason == "wrong_mode" =>
                    {
                        return Err(ServerSyncError::Outdated);
                    }
                    PushResult::Rejected(reason) => {
                        tracing::warn!(document = %target.doc_type.filename(), %reason, "the server did not take a record");
                        has_refused = true;
                        report.refused.get_or_insert(reason);
                    }
                }
            }
        }
        if !has_refused {
            mark_sent(state, target, heads);
        }
        Ok(())
    }

    /// サーバに登録していないメンバーの変更をサーバが確かめられるよう、その人の鍵の一覧を届ける
    async fn introduce<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        user: &UserId,
    ) -> Result<(), ServerSyncError> {
        let Some(user) = self.users.find_by_id(user).await? else {
            return Ok(());
        };
        let Some(person) = user
            .signing_root
            .as_deref()
            .and_then(|root| parse_principal(user.id, root))
        else {
            return Ok(());
        };
        // 効かない項目が 1 つでもあると、サーバはまとめて断る
        let entries: Vec<KeyEntry> = user
            .signing_keys
            .iter()
            .filter_map(|entry| KeyEntry::from_json(entry).ok())
            .collect();
        let list = KeyList::evaluate(person.user, person.root, &entries);
        let in_effect: Vec<String> = entries
            .iter()
            .filter(|entry| list.is_in_effect(entry))
            .map(KeyEntry::to_json)
            .collect();
        let keys = to_values(&in_effect)?;
        let added = self
            .server_sessions
            .call(&run.identity.connection, run.store, |client, token| {
                let keys = Keys { keys: keys.clone() };
                async move { client.add_keys_of(&token, &person, keys).await }
            })
            .await;
        match added {
            // 本人が届けた後で失効した鍵の承認などを含むと、サーバは受け取らない。すでに知っている鍵なら困らない
            Err(ServerSyncError::Refused(reason)) => {
                tracing::warn!(%reason, "the server did not take a member's keys");
                Ok(())
            }
            other => other.map(|_| ()),
        }
    }
}

fn mark_sent(state: &mut ServerState, target: &Target, heads: Vec<ChangeHash>) {
    if let Some(space) = state.spaces.get_mut(&target.space.space_id.0) {
        space.set_heads(heads);
        space.is_sent = true;
    }
}

/// 前の同期で覚えたこと。サーバのデータベースが替わっていれば忘れる
fn load_state<S>(
    dir: &Path,
    run: &Run<'_, S>,
    status: &SyncStatus,
) -> Result<ServerState, RepositoryError> {
    let mut state = ServerState::load(dir, &run.identity.connection.device_id)?;
    if state.store_id != Some(status.store_id) {
        state = ServerState {
            store_id: Some(status.store_id),
            content: state.content,
            target: state.target,
            accepts_readable: state.accepts_readable,
            spaces: Default::default(),
        };
    }
    let on_server: HashSet<_> = status.spaces.iter().map(|s| s.space_id.0).collect();
    state.spaces.retain(|id, _| on_server.contains(id));
    Ok(state)
}
