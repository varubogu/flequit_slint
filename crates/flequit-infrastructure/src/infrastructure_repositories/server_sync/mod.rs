//! [`ServerSyncPort`] の実装
//!
//! 受け取った荷を同期フォルダの相手の端末と同じ形に並べ、取り込みと作り直しは同期フォルダと共通の
//! 処理で行う。
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`

mod calendar;
mod incoming;
mod keys;
mod mode_change;
mod outgoing;
mod run;
mod session;
mod sharing;
mod state;
mod web_access;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_core::ports::server_sync::{
    PendingJoin, ServerAccount, ServerConnection, ServerDeviceRequest, ServerIdentity,
    ServerPrivacy, ServerSyncError, ServerSyncPort, ServerSyncReport,
};
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyId, KeyList, SignedDocumentId};
use flequit_model::types::id_types::{DeviceId, ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_sync::api::{
    AskForApproval, CreateSpace, Keys, LinkRequest, Me, SpaceSummary, SyncStatus, WireItem,
};
use flequit_sync::{
    AccessListDraft, ContentMode, DocumentKind, KeyRing, LinkProof, Principal, ReceiveSecret,
    SpaceId,
};
use flequit_types::errors::repository_error::RepositoryError;
use serde_json::Value;
use uuid::Uuid;

use super::InfrastructureRepositories;
use super::folder_sync::not_configured;
use super::signing::{device_key, receive_key_entry, recovery_key};
use crate::automerge_sync::change::project_document_key;
use crate::folder_sync::evaluate_key_list;

use incoming::Received;
use keys::is_trusted;
use run::{MAX_ROUNDS, Run};
use session::{RemoteLogin, RemoteNotices};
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

/// `person` の鍵の一覧の項目のうち、効いているもの。効かない項目が 1 つでもあると、サーバはまとめて断る
fn keys_in_effect(person: &Principal, entries: &[KeyEntry]) -> Result<Vec<Value>, RepositoryError> {
    let list = KeyList::evaluate(person.user, person.root, entries);
    let in_effect: Vec<String> = entries
        .iter()
        .filter(|entry| list.is_in_effect(entry))
        .map(KeyEntry::to_json)
        .collect();
    to_values(&in_effect)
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
        let mode = self.content_of(&identity.connection).await?;
        let doc = signed_id(doc_type);
        let hex = doc.to_hex();
        let space = self
            .server_sessions
            .call(&identity.connection, store, |client, token| {
                let doc = hex.clone();
                async move {
                    let request = CreateSpace { doc, kind, mode };
                    client.create_space(&token, request).await
                }
            })
            .await?
            .space_id;
        let (ring, keys) = match mode {
            ContentMode::Readable => (None, None),
            ContentMode::Sealed => {
                let (ring, keys) = self.first_keys(identity, space, store).await?;
                (Some(ring), Some(keys))
            }
        };
        let draft = AccessListDraft {
            space,
            doc,
            owner: principal(identity)?,
            members: Vec::new(),
            content: mode,
            key_epoch: ring.as_ref().map(KeyRing::epoch),
        };
        self.sign_and_send(identity, None, draft, keys, store)
            .await?;
        if let Some(ring) = &ring {
            self.server_sessions.key_rings.keep(space, ring);
        }
        Ok(space)
    }

    /// 通し番号 `after` より後の荷をすべて受け取る
    async fn receive<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        space: &SpaceSummary,
        doc: SignedDocumentId,
        after: u64,
        ring: Option<&KeyRing>,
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
                if !fits(&item.item, ring) {
                    // 受け取る間に方式か鍵が変わった。読み飛ばさず、一覧から見直す
                    return Err(ServerSyncError::Outdated);
                }
                received.add(doc, item, ring);
            }
            if !page.has_more || received.last <= after {
                return Ok(received);
            }
        }
    }

    /// `user` のプロフィールを置き場から受け取り、起点 `root` で確かめて取り込む
    async fn adopt_profile_from<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        space: &SpaceSummary,
        user: &UserId,
        root: &str,
        store: &S,
    ) -> Result<bool, ServerSyncError> {
        let profile = DocumentType::Profile(*user);
        let owner = Principal {
            user: *user,
            root: KeyId::from_hex(root).map_err(|e| invalid(e.to_string()))?,
        };
        let connection = &identity.connection;
        let Some(list) = self.current_list(connection, space, store).await? else {
            return Ok(false);
        };
        if list.access.owner != owner {
            return Ok(false);
        }
        let ring = match &list.access.key_epoch {
            None => None,
            Some(epoch) => {
                let keys = self.key_list_of(identity, &owner, store).await?;
                let ring = match is_trusted(&list, &keys) {
                    true => {
                        self.open_keys(identity, space.space_id, epoch, store)
                            .await?
                    }
                    false => None,
                };
                // まだこの端末に鍵が届いていない
                let Some(ring) = ring else {
                    return Ok(false);
                };
                Some(ring)
            }
        };
        let received = self
            .receive(
                connection,
                space,
                signed_id(&profile),
                0,
                ring.as_ref(),
                store,
            )
            .await?;
        let dir = self.server_dir()?;
        let peer = state::incoming_dir(&dir, &identity.connection.device_id);
        clear_dir(&peer)?;
        let document = self.document(&profile).await?;
        received.write(&document, &dir, &peer)?;
        let has_adopted = self
            .import_profile(std::slice::from_ref(&peer), &received.changes, user, root)
            .await;
        clear_dir(&peer)?;
        Ok(has_adopted?)
    }
}

/// 荷が、`ring` で開けるはずのものか（封をしない置き場では `ring` が無い）
fn fits(item: &WireItem, ring: Option<&KeyRing>) -> bool {
    match (ring, item.mode) {
        (None, ContentMode::Readable) => true,
        (Some(ring), ContentMode::Sealed) => {
            item.epoch.is_none_or(|epoch| epoch <= ring.epoch().epoch)
        }
        _ => false,
    }
}

fn is_owned(space: &SpaceSummary) -> bool {
    space.role == MemberRole::Owner.as_str()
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
    type Notices = RemoteNotices;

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
        let content = login.content();
        let connection = self.server_sessions.finish(login, store).await?;
        let dir = self.server_dir()?;
        let mut state = ServerState::load(&dir, &connection.device_id)?;
        state.content = Some(content);
        state.target = None;
        state.accepts_readable = false;
        state.save(&dir, &connection.device_id)?;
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
        entries: &[String],
        store: &S,
    ) -> Result<ServerAccount, ServerSyncError> {
        let key = device_key(&identity.key_device_id, store)?
            .ok_or_else(|| invalid("this device has no signing key"))?;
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
        let entries: Vec<KeyEntry> = entries
            .iter()
            .filter_map(|entry| KeyEntry::from_json(entry).ok())
            .collect();
        let keys = keys_in_effect(&principal, &entries)?;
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
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let entry = receive_key_entry(&identity.user_id, &identity.key_device_id, store)?
            .ok_or_else(|| invalid("this device has no signing key"))?;
        let receive_key: Value =
            serde_json::from_str(&entry).map_err(|e| invalid(e.to_string()))?;
        self.server_sessions
            .call(&identity.connection, store, |client, token| {
                let receive_key = receive_key.clone();
                async move {
                    client
                        .request_approval(&token, AskForApproval { receive_key })
                        .await
                }
            })
            .await
    }

    fn server_privacy(
        &self,
        connection: &ServerConnection,
    ) -> Result<ServerPrivacy, RepositoryError> {
        let state = ServerState::load(&self.server_dir()?, &connection.device_id)?;
        Ok(ServerPrivacy {
            hides_content: state.hides_content(),
            is_about_to_hide: state.target == Some(ContentMode::Sealed),
            asks_to_read: state.asks_to_read(),
        })
    }

    fn let_server_read(&self, connection: &ServerConnection) -> Result<(), RepositoryError> {
        let dir = self.server_dir()?;
        let mut state = ServerState::load(&dir, &connection.device_id)?;
        if state.asks_to_read() {
            state.accepts_readable = true;
            state.save(&dir, &connection.device_id)?;
        }
        Ok(())
    }

    async fn share_server_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        self.share_all_keys(identity, store).await
    }

    async fn recover_server_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        recovery_code: &str,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let recovery = recovery_key(&identity.root, recovery_code)?;
        let secret = ReceiveSecret::from_recovery(&recovery.to_bytes());
        self.recover_keys(identity, &secret, store).await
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
                receive_key: request.receive_key.to_string(),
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
            .filter(|entry| list.is_in_effect(entry))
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
        let hex = signed_id(&DocumentType::Profile(identity.user_id)).to_hex();
        let status = self.space_status(&identity.connection, store).await?;
        let Some(space) = status
            .spaces
            .iter()
            .find(|space| space.doc == hex && is_owned(space) && space.last_seq > 0)
        else {
            return Ok(false);
        };
        self.adopt_profile_from(identity, space, &identity.user_id, &identity.root, store)
            .await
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
        let run = Run {
            identity,
            me: principal(identity)?,
            skip,
            store,
        };
        let mut report = ServerSyncReport::default();
        for _ in 0..MAX_ROUNDS {
            if !self.sync_round(&run, &mut report).await? {
                break;
            }
        }
        report.received.rebuilt_projects.sort();
        report.received.rebuilt_projects.dedup();
        Ok(report)
    }

    async fn server_notices<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        store: &S,
    ) -> Result<Self::Notices, ServerSyncError> {
        self.server_sessions.listen(connection, store).await
    }

    async fn add_server_project<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        project_id: &ProjectId,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        if self
            .server_projects(&identity.connection)?
            .contains(project_id)
        {
            return Ok(());
        }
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

    pub(super) fn offline<T>() -> Result<T, ServerSyncError> {
        Err(ServerSyncError::Unreachable(
            "no server in this test".into(),
        ))
    }

    #[async_trait]
    impl ServerSyncPort for MockInfrastructureRepositories {
        type Login = RemoteLogin;
        type Notices = RemoteNotices;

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
            _: &[String],
            _: &S,
        ) -> Result<ServerAccount, ServerSyncError> {
            offline()
        }

        async fn request_approval<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        fn server_privacy(&self, _: &ServerConnection) -> Result<ServerPrivacy, RepositoryError> {
            Ok(ServerPrivacy::default())
        }

        fn let_server_read(&self, _: &ServerConnection) -> Result<(), RepositoryError> {
            Err(not_configured())
        }

        async fn share_server_keys<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn recover_server_keys<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &str,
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

        async fn server_notices<S: SecretStore>(
            &self,
            _: &ServerConnection,
            _: &S,
        ) -> Result<Self::Notices, ServerSyncError> {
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
