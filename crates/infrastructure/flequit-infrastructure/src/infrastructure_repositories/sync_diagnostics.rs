//! Automerge 同期キューの診断と再投入

use async_trait::async_trait;
use flequit_core::ports::infrastructure_repositories::{
    FailedSyncChange, SyncDiagnosticsPort, SyncQueueSummary, SyncRepairReport, SyncRequeueReport,
};
use flequit_types::errors::repository_error::RepositoryError;

use super::InfrastructureRepositories;
use super::folder_sync::not_configured;

impl InfrastructureRepositories {
    /// 同期の初めに、手元の書き込みを Automerge へ反映し終える
    ///
    /// 反映を諦めた変更も直す。残したままほかの端末の変更を取り込んで SQLite を作り直すと、その変更が消える。
    pub(super) async fn apply_local_changes(&self) -> Result<(), RepositoryError> {
        let processor = self
            .unified_manager
            .automerge_sync()
            .ok_or_else(not_configured)?;
        processor.process_pending().await?;
        self.repair_failed_sync_changes().await?;
        Ok(())
    }
}

#[async_trait]
impl SyncDiagnosticsPort for InfrastructureRepositories {
    async fn sync_queue_summary(&self) -> Result<Option<SyncQueueSummary>, RepositoryError> {
        match self.unified_manager.automerge_sync() {
            Some(processor) => processor.summary().await.map(Some),
            None => Ok(None),
        }
    }

    async fn failed_sync_changes(
        &self,
        limit: u64,
    ) -> Result<Vec<FailedSyncChange>, RepositoryError> {
        match self.unified_manager.automerge_sync() {
            Some(processor) => processor.failed_changes(limit).await,
            None => Ok(Vec::new()),
        }
    }

    async fn requeue_failed_sync_changes(
        &self,
        ids: &[i64],
    ) -> Result<SyncRequeueReport, RepositoryError> {
        match self.unified_manager.automerge_sync() {
            Some(processor) => processor.requeue_failed(ids).await,
            None => Ok(SyncRequeueReport {
                not_failed: ids.to_vec(),
                ..SyncRequeueReport::default()
            }),
        }
    }

    async fn repair_failed_sync_changes(&self) -> Result<SyncRepairReport, RepositoryError> {
        match (
            self.unified_manager.automerge_sync(),
            self.unified_manager.sqlite_repositories(),
        ) {
            (Some(processor), Some(sqlite)) => processor.repair_failed(sqlite).await,
            _ => Ok(SyncRepairReport::default()),
        }
    }
}
