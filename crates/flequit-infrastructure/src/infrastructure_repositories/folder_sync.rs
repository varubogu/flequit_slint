//! [`FolderSyncPort`] の実装
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`

use std::collections::HashMap;
use std::path::Path;

use async_trait::async_trait;
use flequit_core::ports::folder_sync::{
    FolderSyncPort, FolderSyncReport, FolderSyncRequest, FolderUser, PendingDevice, QuarantinedItem,
};
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::signatures::{KeyId, KeyList, PublicKey, confirmation_code};
use flequit_model::types::id_types::{DeviceId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_types::errors::repository_error::RepositoryError;

use super::InfrastructureRepositories;
use crate::folder_sync::{
    DeviceRequest, Quarantine, Rebuild, Rebuilder, SyncFolder, evaluate_key_list, export_document,
    import_document, peer_projects, users_in_folder, users_in_profile,
};

fn not_configured() -> RepositoryError {
    RepositoryError::ConfigurationError(
        "folder sync needs both SQLite and Automerge storage".to_string(),
    )
}

impl InfrastructureRepositories {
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
            queue: processor.queue().repository(),
        })
    }

    /// 手元の②すべての鍵の一覧と起点
    async fn key_lists(&self) -> Result<(Vec<KeyList>, HashMap<UserId, String>), RepositoryError> {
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
}

fn note(report: &mut FolderSyncReport, rebuild: Rebuild) -> bool {
    match rebuild {
        Rebuild::Done => true,
        Rebuild::Interrupted => {
            report.interrupted = true;
            false
        }
        Rebuild::Missing => false,
    }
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
        let processor = self
            .unified_manager
            .automerge_sync()
            .ok_or_else(not_configured)?;
        // 書き出す前に、手元の書き込みを Automerge へ反映し終える
        processor.process_pending().await?;

        let folder = SyncFolder::new(&request.folder);
        let device_dir = folder.device_dir(&request.device_id);
        let mut report = FolderSyncReport::default();

        let mut send: Vec<DocumentType> = request
            .send_projects
            .iter()
            .map(|id| DocumentType::Project(*id))
            .collect();
        send.push(DocumentType::Profile(request.user_id));
        send.push(DocumentType::Preferences(request.user_id));
        for doc_type in &send {
            if export_document(&documents, self.signing_state(), doc_type, &device_dir).await? {
                report.sent_documents += 1;
            }
        }

        let peers = folder.peer_dirs(&request.device_id)?;
        if peers.is_empty() {
            return Ok(report);
        }
        let rebuilder = self.rebuilder()?;

        // プロフィールを先に取り込む（承認された鍵を、続く文書の確認に使うため）
        let (lists, roots) = self.key_lists().await?;
        let profile = DocumentType::Profile(request.user_id);
        let (applied, quarantined) =
            import_document(&documents, &profile, &peers, &lists, &roots).await?;
        report.applied_changes += applied;
        report.quarantined_changes += quarantined;
        if applied > 0 && note(&mut report, rebuilder.profile(&request.user_id).await?) {
            report.user_rebuilt = true;
        }

        let (lists, roots) = self.key_lists().await?;
        let mut projects: Vec<_> = peer_projects(&peers)?
            .into_iter()
            .filter(|id| !request.skip_projects.contains(id))
            .collect();
        projects.sort();
        for project_id in projects {
            let doc_type = DocumentType::Project(project_id);
            let (applied, quarantined) =
                import_document(&documents, &doc_type, &peers, &lists, &roots).await?;
            report.applied_changes += applied;
            report.quarantined_changes += quarantined;
            if applied > 0 && note(&mut report, rebuilder.project(&project_id).await?) {
                report.rebuilt_projects.push(project_id);
            }
        }

        let preferences = DocumentType::Preferences(request.user_id);
        let (applied, quarantined) =
            import_document(&documents, &preferences, &peers, &lists, &roots).await?;
        report.applied_changes += applied;
        report.quarantined_changes += quarantined;
        if applied > 0 && note(&mut report, rebuilder.preferences(&request.user_id).await?) {
            report.user_rebuilt = true;
        }
        Ok(report)
    }

    fn folder_users(
        &self,
        folder: &Path,
        me: &DeviceId,
    ) -> Result<Vec<FolderUser>, RepositoryError> {
        Ok(users_in_folder(&SyncFolder::new(folder), me)?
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
    ) -> Result<bool, RepositoryError> {
        let documents = self
            .unified_manager
            .document_manager()
            .ok_or_else(not_configured)?
            .clone();
        let folder = SyncFolder::new(folder);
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
        let roots = HashMap::from([(*user_id, root)]);
        let profile = DocumentType::Profile(*user_id);
        import_document(&documents, &profile, &peers, &[], &roots).await?;
        Ok(matches!(
            self.rebuilder()?.profile(user_id).await?,
            Rebuild::Done
        ))
    }

    fn write_device_request(
        &self,
        folder: &Path,
        user_id: &UserId,
        device_id: &DeviceId,
        public_key: &str,
        device_name: &str,
    ) -> Result<(), RepositoryError> {
        SyncFolder::new(folder).write_request(&DeviceRequest {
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
        Ok(SyncFolder::new(folder)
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
        SyncFolder::new(folder).remove_request(device_id)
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
            Some(dir) => Quarantine::discard_all(dir),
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
    ) -> Result<bool, RepositoryError> {
        Ok(false)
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
