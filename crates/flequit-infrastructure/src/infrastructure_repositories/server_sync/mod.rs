//! [`ServerSyncPort`] の実装
//!
//! 受け取った荷を同期フォルダの相手の端末と同じ形に並べ、取り込みと作り直しは同期フォルダと共通の
//! 処理で行う。
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`

mod incoming;
mod outgoing;
mod session;
mod state;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_core::ports::server_sync::{
    PendingJoin, ServerAccount, ServerConnection, ServerDeviceRequest, ServerIdentity,
    ServerSyncError, ServerSyncPort, ServerSyncReport,
};
use flequit_core::ports::signing::{SecretStore, device_key_secret_name};
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::infrastructure::task_projects::member::read_members;
use flequit_infrastructure_automerge::signatures::{
    KeyEntry, KeyEntryOp, KeyId, SecretKey, SignedDocumentId,
};
use flequit_model::types::id_types::{DeviceId, ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_sync::api::{
    CreateSpace, Keys, LinkRequest, Me, PushItems, PushResult, PutAccess, SpaceSummary, SyncStatus,
};
use flequit_sync::{
    AccessList, AccessListDraft, ContentMode, DocumentKind, LinkProof, Principal, SpaceId,
};
use flequit_types::errors::repository_error::RepositoryError;
use serde_json::Value;
use uuid::Uuid;

use super::InfrastructureRepositories;
use super::folder_sync::{Incoming, not_configured};
use crate::automerge_sync::change::project_document_key;
use crate::folder_sync::{Quarantine, evaluate_key_list};

use incoming::Received;
use session::RemoteLogin;
use state::{ServerState, SpaceState};

pub(crate) use session::ServerSessions;
pub(crate) use state::forget_received;

fn invalid(what: impl Into<String>) -> RepositoryError {
    RepositoryError::InvalidOperation(what.into())
}

fn principal(identity: &ServerIdentity) -> Result<Principal, RepositoryError> {
    Ok(Principal {
        user: identity.user_id,
        root: KeyId::from_hex(&identity.root).map_err(|e| invalid(e.to_string()))?,
    })
}

fn account(me: Me) -> Result<ServerAccount, ServerSyncError> {
    let user = match (me.user_id, me.root) {
        (Some(id), Some(root)) => {
            let id = UserId::try_from_str(&id)
                .map_err(|_| ServerSyncError::Refused("the server sent a bad user".into()))?;
            Some((id, root))
        }
        _ => None,
    };
    Ok(ServerAccount {
        user,
        is_approved: me.is_approved,
        email: me.email,
    })
}

fn to_values(entries: &[String]) -> Result<Vec<Value>, RepositoryError> {
    entries
        .iter()
        .map(|entry| serde_json::from_str(entry).map_err(|e| invalid(format!("key entry: {e}"))))
        .collect()
}

fn signed_id(doc_type: &DocumentType) -> SignedDocumentId {
    SignedDocumentId::for_filename(&doc_type.filename())
}

/// 同期する置き場 1 つ
struct Target {
    space: SpaceSummary,
    doc_type: DocumentType,
}

impl InfrastructureRepositories {
    fn server_dir(&self) -> Result<PathBuf, RepositoryError> {
        Ok(self
            .automerge_dir()
            .ok_or_else(not_configured)?
            .to_path_buf())
    }

    async fn space_status<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<SyncStatus, ServerSyncError> {
        self.server_sessions
            .call(connection, store, |client, token| async move {
                client.status(&token).await
            })
            .await
    }

    /// 自分だけが読める置き場を作る
    async fn open_space<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        doc_type: &DocumentType,
        kind: DocumentKind,
        store: &S,
    ) -> Result<SpaceId, ServerSyncError> {
        let key = self
            .signing_state()
            .and_then(|signing| signing.key())
            .ok_or_else(|| invalid("this device has no signing key yet"))?;
        let doc = signed_id(doc_type);
        let hex = doc.to_hex();
        let space = self
            .server_sessions
            .call(&identity.connection, store, |client, token| {
                let doc = hex.clone();
                async move { client.create_space(&token, CreateSpace { doc, kind }).await }
            })
            .await?
            .space_id;
        let list = AccessList::sign(
            &key,
            None,
            AccessListDraft {
                space,
                doc,
                owner: principal(identity)?,
                members: Vec::new(),
                content: ContentMode::Readable,
                key_epoch: None,
            },
        )
        .map_err(|e| invalid(e.to_string()))?;
        let list: Value =
            serde_json::from_str(&list.to_json()).map_err(|e| invalid(e.to_string()))?;
        self.server_sessions
            .call(&identity.connection, store, |client, token| {
                let list = list.clone();
                async move { client.put_access(&token, space, PutAccess { list }).await }
            })
            .await?;
        Ok(space)
    }

    /// 通し番号 `after` より後の荷をすべて受け取る
    async fn receive<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        space: &SpaceSummary,
        doc: SignedDocumentId,
        after: u64,
        store: &S,
    ) -> Result<Received, ServerSyncError> {
        let id = space.space_id;
        let mut received = Received::after(after);
        loop {
            let after = received.last;
            let page = self
                .server_sessions
                .call(connection, store, |client, token| async move {
                    client.items(&token, id, after).await
                })
                .await?;
            for item in &page.items {
                received.add(doc, item);
            }
            if !page.has_more || received.last <= after {
                return Ok(received);
            }
        }
    }

    /// 受け取った荷を `peer` に並べる。取り込むものが無ければ `None`
    #[allow(clippy::too_many_arguments)]
    async fn collect<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        space: &SpaceSummary,
        known: Option<&DocumentType>,
        skip: &HashSet<ProjectId>,
        state: &mut ServerState,
        peer: &Path,
        store: &S,
    ) -> Result<Option<(DocumentType, Vec<Vec<u8>>)>, ServerSyncError> {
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
            self.receive(connection, space, doc, after, store).await?
        } else {
            Received::after(after)
        };
        let doc_type = match known {
            Some(doc_type) => doc_type.clone(),
            None => match received.project_id(doc) {
                Some(id) if skip.contains(&id) => return Ok(None),
                Some(id) => DocumentType::Project(id),
                // 送っている途中か、読めない中身。次の同期でまた見る
                None => return Ok(None),
            },
        };
        if after > 0 && received.has_gap(&dir, &doc_type)? {
            received = self.receive(connection, space, doc, 0, store).await?;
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

    /// サーバに無い荷を送る
    async fn send<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        target: &Target,
        state: &mut ServerState,
        report: &mut ServerSyncReport,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let document = self.document(&target.doc_type).await?;
        let heads = document.heads();
        let Some(space_state) = state.spaces.get_mut(&target.space.space_id.0) else {
            return Ok(());
        };
        if heads.is_empty() || space_state.has_sent(heads.clone()) {
            return Ok(());
        }
        if matches!(target.doc_type, DocumentType::Project(_))
            && self.is_shared(&document, identity).await?
        {
            return Ok(());
        }
        let Some(signing) = self.signing_state().filter(|state| state.key().is_some()) else {
            return Ok(());
        };
        signing.ensure_adopted(&document);
        let entries = match self.users.find_by_id(&identity.user_id).await? {
            Some(user) => user.signing_keys,
            None => return Ok(()),
        };
        let Some(keys) = evaluate_key_list(identity.user_id, &identity.root, &entries) else {
            return Ok(());
        };
        let dir = self.server_dir()?;
        let items = outgoing::missing_items(&document, &dir, &keys, &target.space.record_seqs)?;
        let mut is_sent = true;
        for batch in outgoing::batches(items) {
            let space = target.space.space_id;
            let results = self
                .server_sessions
                .call(&identity.connection, store, |client, token| {
                    let items = batch.clone();
                    async move { client.push(&token, space, PushItems { items }).await }
                })
                .await?
                .results;
            for result in results {
                match result {
                    PushResult::Stored(_) => report.sent_items += 1,
                    PushResult::Rejected(reason) => {
                        tracing::warn!(document = %target.doc_type.filename(), %reason, "the server did not take a record");
                        is_sent = false;
                        report.refused.get_or_insert(reason);
                    }
                }
            }
        }
        space_state.set_heads(heads);
        space_state.is_sent = is_sent;
        Ok(())
    }

    /// 自分のほかにメンバーがいるか。メンバーの鍵をサーバが知らないので、まだ送れない
    async fn is_shared(
        &self,
        document: &flequit_infrastructure_automerge::infrastructure::document::Document,
        identity: &ServerIdentity,
    ) -> Result<bool, RepositoryError> {
        Ok(read_members(document)
            .await?
            .iter()
            .any(|member| member.user_id != identity.user_id))
    }

    /// 署名の文書 ID から、手元で知っている文書を引く表
    async fn known_documents(
        &self,
        identity: &ServerIdentity,
        state: &ServerState,
    ) -> Result<HashMap<String, DocumentType>, RepositoryError> {
        let mut known = vec![
            DocumentType::Profile(identity.user_id),
            DocumentType::Preferences(identity.user_id),
        ];
        known.extend(state.spaces.values().filter_map(SpaceState::doc_type));
        let projects = self.projects.find_all().await?;
        known.extend(
            projects
                .iter()
                .map(|project| DocumentType::Project(project.id)),
        );
        Ok(known
            .into_iter()
            .map(|doc_type| (signed_id(&doc_type).to_hex(), doc_type))
            .collect())
    }

    /// プロフィールと個人設定の置き場を、無ければ作る。作ったら `true`
    async fn ensure_own_spaces<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        status: &SyncStatus,
        store: &S,
    ) -> Result<bool, ServerSyncError> {
        let mut has_created = false;
        for (doc_type, kind) in [
            (
                DocumentType::Profile(identity.user_id),
                DocumentKind::Profile,
            ),
            (
                DocumentType::Preferences(identity.user_id),
                DocumentKind::Preferences,
            ),
        ] {
            let doc = signed_id(&doc_type).to_hex();
            if !status.spaces.iter().any(|space| space.doc == doc) {
                self.open_space(identity, &doc_type, kind, store).await?;
                has_created = true;
            }
        }
        Ok(has_created)
    }
}

fn is_owned(space: &SpaceSummary) -> bool {
    space.role == MemberRole::Owner.as_str() && space.mode == ContentMode::Readable
}

fn clear_dir(dir: &Path) -> Result<(), RepositoryError> {
    match std::fs::remove_dir_all(dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(RepositoryError::IOError(error.to_string()))
        }
        _ => Ok(()),
    }
}

#[async_trait]
impl ServerSyncPort for InfrastructureRepositories {
    type Login = RemoteLogin;

    async fn begin_login(
        &self,
        url: &str,
        device_id: &DeviceId,
        device_name: &str,
    ) -> Result<Self::Login, ServerSyncError> {
        ServerSessions::begin(url, device_id, device_name).await
    }

    async fn finish_login<S: SecretStore>(
        &self,
        login: Self::Login,
        store: &S,
    ) -> Result<(ServerConnection, ServerAccount), ServerSyncError> {
        let connection = self.server_sessions.finish(login, store).await?;
        let account = self.server_account(&connection, store).await?;
        Ok((connection, account))
    }

    async fn sign_out<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        ServerState::remove(&self.server_dir()?, &connection.device_id)?;
        self.server_sessions.end(connection, store).await
    }

    async fn server_account<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<ServerAccount, ServerSyncError> {
        let me = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.me(&token).await
            })
            .await?;
        account(me)
    }

    async fn link_user<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        key_device_id: &DeviceId,
        entries: &[String],
        store: &S,
    ) -> Result<ServerAccount, ServerSyncError> {
        let secret: [u8; 32] = store
            .read_secret(&device_key_secret_name(key_device_id))
            .map_err(|e| RepositoryError::IOError(format!("could not read the device key: {e}")))?
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| invalid("this device has no signing key"))?;
        let key = SecretKey::from_bytes(&secret);
        let principal = principal(identity)?;
        let connection = &identity.connection;
        let challenge = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.challenge(&token).await
            })
            .await?;
        let nonce: [u8; 32] = hex::decode(&challenge.nonce)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| ServerSyncError::Refused("the server sent a bad challenge".into()))?;
        let proof = LinkProof::sign(&key, &connection.url, &nonce, principal);
        let keys = to_values(entries)?;
        let me = self
            .server_sessions
            .call(connection, store, |client, token| {
                let request = LinkRequest {
                    user_id: identity.user_id.to_string(),
                    root: identity.root.clone(),
                    public_key: hex::encode(proof.public_key.as_bytes()),
                    nonce: challenge.nonce.clone(),
                    sig: URL_SAFE_NO_PAD.encode(proof.sig),
                    keys: keys.clone(),
                };
                async move { client.link(&token, request).await }
            })
            .await?;
        account(me)
    }

    async fn request_approval<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        self.server_sessions
            .call(connection, store, |client, token| async move {
                client.request_approval(&token).await
            })
            .await
    }

    async fn device_requests<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Vec<ServerDeviceRequest>, ServerSyncError> {
        let requests = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.device_requests(&token).await
            })
            .await?;
        Ok(requests
            .requests
            .into_iter()
            .map(|request| ServerDeviceRequest {
                id: request.id.to_string(),
                public_key: request.public_key,
                device_name: request.device_name,
            })
            .collect())
    }

    async fn remove_server_device_request<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        id: &str,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let id = Uuid::parse_str(id).map_err(|e| invalid(e.to_string()))?;
        self.server_sessions
            .call(connection, store, |client, token| async move {
                client.remove_device_request(&token, id).await
            })
            .await
    }

    async fn server_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<Vec<String>, ServerSyncError> {
        let keys = self
            .server_sessions
            .call(&identity.connection, store, |client, token| async move {
                client.keys(&token).await
            })
            .await?;
        let entries: Vec<String> = keys.keys.iter().map(Value::to_string).collect();
        let Some(list) = evaluate_key_list(identity.user_id, &identity.root, &entries) else {
            return Ok(Vec::new());
        };
        Ok(entries
            .iter()
            .filter_map(|entry| KeyEntry::from_json(entry).ok())
            .filter(|entry| {
                let is_known = match &entry.op {
                    KeyEntryOp::Add { public_key, .. } => list.key(&public_key.key_id()).is_some(),
                    KeyEntryOp::Revoke { key, .. } => list.key(key).is_some(),
                };
                entry.user == identity.user_id
                    && is_known
                    && list
                        .key(&entry.by)
                        .is_some_and(|by| entry.verify(&by.public_key))
            })
            .map(|entry| entry.to_json())
            .collect())
    }

    async fn add_server_keys<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        entries: &[String],
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let keys = to_values(entries)?;
        self.server_sessions
            .call(connection, store, |client, token| {
                let keys = Keys { keys: keys.clone() };
                async move { client.add_keys(&token, keys).await }
            })
            .await?;
        Ok(())
    }

    async fn adopt_server_profile<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<bool, ServerSyncError> {
        let profile = DocumentType::Profile(identity.user_id);
        let doc = signed_id(&profile);
        let hex = doc.to_hex();
        let status = self.space_status(&identity.connection, store).await?;
        let Some(space) = status
            .spaces
            .iter()
            .find(|space| space.doc == hex && is_owned(space) && space.last_seq > 0)
        else {
            return Ok(false);
        };
        let received = self
            .receive(&identity.connection, space, doc, 0, store)
            .await?;
        let dir = self.server_dir()?;
        let peer = state::incoming_dir(&dir, &identity.connection.device_id);
        clear_dir(&peer)?;
        let document = self.document(&profile).await?;
        received.write(&document, &dir, &peer)?;
        let has_adopted = self
            .import_profile(
                std::slice::from_ref(&peer),
                &received.changes,
                &identity.user_id,
                &identity.root,
            )
            .await;
        clear_dir(&peer)?;
        Ok(has_adopted?)
    }

    async fn sync_server<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        skip: &HashSet<ProjectId>,
        store: &S,
    ) -> Result<ServerSyncReport, ServerSyncError> {
        // 受け取る前に、手元の書き込みを Automerge へ反映し終える（残っていると作り直せない）
        self.unified_manager
            .automerge_sync()
            .ok_or_else(not_configured)?
            .process_pending()
            .await?;
        let connection = &identity.connection;
        let mut status = self.space_status(connection, store).await?;
        if self.ensure_own_spaces(identity, &status, store).await? {
            status = self.space_status(connection, store).await?;
        }

        let dir = self.server_dir()?;
        let mut state = ServerState::load(&dir, &connection.device_id)?;
        if state.store_id != Some(status.store_id) {
            state = ServerState {
                store_id: Some(status.store_id),
                spaces: Default::default(),
            };
        }
        let on_server: HashSet<Uuid> = status.spaces.iter().map(|s| s.space_id.0).collect();
        state.spaces.retain(|id, _| on_server.contains(id));

        let known = self.known_documents(identity, &state).await?;
        let peer = state::incoming_dir(&dir, &connection.device_id);
        clear_dir(&peer)?;
        std::fs::create_dir_all(&peer).map_err(|e| RepositoryError::IOError(e.to_string()))?;
        let mut report = ServerSyncReport::default();
        let mut loose = HashMap::new();
        let mut targets = Vec::new();
        for space in status.spaces.into_iter().filter(is_owned) {
            let doc_type = known.get(&space.doc);
            if let Some(DocumentType::Project(id)) = doc_type
                && skip.contains(id)
            {
                // 載っていることは画面に出す
                state
                    .spaces
                    .entry(space.space_id.0)
                    .or_insert_with(|| SpaceState::new(&DocumentType::Project(*id)));
                continue;
            }
            if let Some((doc_type, changes)) = self
                .collect(connection, &space, doc_type, skip, &mut state, &peer, store)
                .await?
            {
                loose.insert(doc_type, changes);
            }
            if let Some(doc_type) = state
                .spaces
                .get(&space.space_id.0)
                .and_then(SpaceState::doc_type)
            {
                targets.push(Target { space, doc_type });
            }
        }

        let has_failed = self
            .import_peers(
                &Incoming {
                    user_id: identity.user_id,
                    peers: std::slice::from_ref(&peer),
                    loose: &loose,
                    include_preferences: true,
                    member_profiles: &[],
                    skip_projects: skip,
                    receive_only: None,
                },
                &mut report.received,
            )
            .await;
        clear_dir(&peer)?;
        has_failed?;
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

        for target in &targets {
            self.send(identity, target, &mut state, &mut report, store)
                .await?;
            state.save(&dir, &connection.device_id)?;
        }
        Ok(report)
    }

    async fn add_server_project<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        project_id: &ProjectId,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let doc_type = DocumentType::Project(*project_id);
        let space = self
            .open_space(identity, &doc_type, DocumentKind::Project, store)
            .await?;
        let dir = self.server_dir()?;
        let mut state = ServerState::load(&dir, &identity.connection.device_id)?;
        state
            .spaces
            .entry(space.0)
            .or_insert_with(|| SpaceState::new(&doc_type));
        state.save(&dir, &identity.connection.device_id)?;
        Ok(())
    }

    async fn remove_server_project<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        project_id: &ProjectId,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let connection = &identity.connection;
        let doc = signed_id(&DocumentType::Project(*project_id)).to_hex();
        let status = self.space_status(connection, store).await?;
        let dir = self.server_dir()?;
        let mut state = ServerState::load(&dir, &connection.device_id)?;
        for space in status
            .spaces
            .iter()
            .filter(|space| space.doc == doc && is_owned(space))
        {
            let id = space.space_id;
            self.server_sessions
                .call(connection, store, |client, token| async move {
                    client.delete_space(&token, id).await
                })
                .await?;
        }
        let document = DocumentType::Project(*project_id).filename();
        state.spaces.retain(|_, space| space.document != document);
        state.save(&dir, &connection.device_id)?;
        Ok(())
    }

    fn server_projects(
        &self,
        connection: &ServerConnection,
    ) -> Result<HashSet<ProjectId>, RepositoryError> {
        let Some(dir) = self.automerge_dir() else {
            return Ok(HashSet::new());
        };
        Ok(ServerState::load(dir, &connection.device_id)?
            .spaces
            .values()
            .filter_map(|space| space.doc_type()?.project_id())
            .collect())
    }

    async fn unsent_server_projects(
        &self,
        connection: &ServerConnection,
    ) -> Result<HashSet<ProjectId>, RepositoryError> {
        let dir = self.server_dir()?;
        let queue = self
            .unified_manager
            .automerge_sync()
            .ok_or_else(not_configured)?
            .queue()
            .repository();
        let mut unsent = HashSet::new();
        for space in ServerState::load(&dir, &connection.device_id)?
            .spaces
            .values()
        {
            let Some(id) = space.doc_type().and_then(|doc| doc.project_id()) else {
                continue;
            };
            let pending = queue
                .count_pending_for_document(&project_document_key(&id))
                .await?;
            let heads = self.document(&DocumentType::Project(id)).await?.heads();
            if pending > 0 || (!heads.is_empty() && !space.has_sent(heads)) {
                unsent.insert(id);
            }
        }
        Ok(unsent)
    }

    fn pending_join(&self) -> Result<Option<PendingJoin>, RepositoryError> {
        match self.automerge_dir() {
            Some(dir) => state::pending_join(dir),
            None => Ok(None),
        }
    }

    fn set_pending_join(&self, pending: Option<&PendingJoin>) -> Result<(), RepositoryError> {
        state::set_pending_join(&self.server_dir()?, pending)
    }
}

/// テスト用: サーバへつながらない
#[cfg(test)]
mod mock {
    use super::*;
    use crate::infrastructure_repositories::mock::MockInfrastructureRepositories;

    fn offline<T>() -> Result<T, ServerSyncError> {
        Err(ServerSyncError::Unreachable(
            "no server in this test".into(),
        ))
    }

    #[async_trait]
    impl ServerSyncPort for MockInfrastructureRepositories {
        type Login = RemoteLogin;

        async fn begin_login(
            &self,
            _: &str,
            _: &DeviceId,
            _: &str,
        ) -> Result<Self::Login, ServerSyncError> {
            offline()
        }

        async fn finish_login<S: SecretStore>(
            &self,
            _: Self::Login,
            _: &S,
        ) -> Result<(ServerConnection, ServerAccount), ServerSyncError> {
            offline()
        }

        async fn sign_out<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn server_account<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<ServerAccount, ServerSyncError> {
            offline()
        }

        async fn link_user<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &DeviceId,
            _: &[String],
            _: &S,
        ) -> Result<ServerAccount, ServerSyncError> {
            offline()
        }

        async fn request_approval<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn device_requests<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<Vec<ServerDeviceRequest>, ServerSyncError> {
            offline()
        }

        async fn remove_server_device_request<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &str,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn server_keys<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &S,
        ) -> Result<Vec<String>, ServerSyncError> {
            offline()
        }

        async fn add_server_keys<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &[String],
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn adopt_server_profile<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &S,
        ) -> Result<bool, ServerSyncError> {
            offline()
        }

        async fn sync_server<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &HashSet<ProjectId>,
            _: &S,
        ) -> Result<ServerSyncReport, ServerSyncError> {
            offline()
        }

        async fn add_server_project<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &ProjectId,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn remove_server_project<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &ProjectId,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        fn server_projects(
            &self,
            _: &ServerConnection,
        ) -> Result<HashSet<ProjectId>, RepositoryError> {
            Ok(HashSet::new())
        }

        async fn unsent_server_projects(
            &self,
            _: &ServerConnection,
        ) -> Result<HashSet<ProjectId>, RepositoryError> {
            Ok(HashSet::new())
        }

        fn pending_join(&self) -> Result<Option<PendingJoin>, RepositoryError> {
            Ok(None)
        }

        fn set_pending_join(&self, _: Option<&PendingJoin>) -> Result<(), RepositoryError> {
            Err(not_configured())
        }
    }
}
