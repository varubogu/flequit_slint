//! 取り込んだ Automerge の文書の内容で SQLite を作り直す
//!
//! 同期キューを通さずに SQLite へ直接書く（通すと Automerge へ書き戻してしまう）。
//! 作り直す間にその文書への新しい書き込みが入っていたら（キューに未反映の行がある）、作り直しをやめる。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use flequit_infrastructure_automerge::infrastructure::document_manager::{
    DocumentManager, DocumentType,
};
use flequit_infrastructure_automerge::infrastructure::task_projects::{
    project::ProjectLocalAutomergeRepository,
    recurrence_rule::RecurrenceRuleLocalAutomergeRepository,
    task_assignments::TaskAssignmentLocalAutomergeRepository,
    task_recurrence::TaskRecurrenceLocalAutomergeRepository,
    task_tag::TaskTagLocalAutomergeRepository,
};
use flequit_infrastructure_automerge::infrastructure::user_preferences::tag_bookmark::TagBookmarkLocalAutomergeRepository;
use flequit_infrastructure_automerge::infrastructure::users::user::UserLocalAutomergeRepository;
use flequit_infrastructure_sqlite::infrastructure::local_sqlite_repositories::LocalSqliteRepositories;
use flequit_infrastructure_sqlite::infrastructure::task_projects::recurrence_rule::RecurrenceRuleLocalSqliteRepository;
use flequit_infrastructure_sqlite::models::automerge_sync_queue::SyncQueueStatus;
use flequit_model::models::task_projects::task::Task;
use flequit_model::traits::TransactionManager;
use flequit_model::types::id_types::{ProjectId, TaskId, UserId};
use flequit_repository::repositories::project_relation_repository_trait::ProjectRelationRepository;
use flequit_types::errors::repository_error::RepositoryError;
use sea_orm::DatabaseTransaction;
use tokio::sync::{Mutex, RwLock};

use super::RebuildMark;
use crate::automerge_sync::AutomergeSyncProcessor;
use crate::automerge_sync::change::{
    preferences_document_key, profile_document_key, project_document_key,
};

/// 作り直しの結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rebuild {
    Done,
    /// 作り直しの間に新しい書き込みが入った。次の同期でやり直す
    Interrupted,
    /// Automerge にその文書の中身が無い
    Missing,
}

pub(crate) struct Rebuilder<'a> {
    pub documents: Arc<Mutex<DocumentManager>>,
    pub sqlite: &'a Arc<RwLock<LocalSqliteRepositories>>,
    pub processor: &'a AutomergeSyncProcessor,
}

/// 親を先に並べる（SQLite は親の無い子を外部キーで拒む）。親が見つからないタスクは最上位にする
fn parents_first(tasks: Vec<Task>) -> Vec<Task> {
    let ids: HashSet<TaskId> = tasks.iter().map(|task| task.id).collect();
    let mut placed: HashSet<TaskId> = HashSet::new();
    let mut pending = tasks;
    let mut ordered = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let before = pending.len();
        let mut rest = Vec::new();
        for mut task in pending {
            match task.parent_task_id {
                Some(parent) if ids.contains(&parent) && !placed.contains(&parent) => {
                    rest.push(task)
                }
                Some(parent) if !ids.contains(&parent) => {
                    task.parent_task_id = None;
                    placed.insert(task.id);
                    ordered.push(task);
                }
                _ => {
                    placed.insert(task.id);
                    ordered.push(task);
                }
            }
        }
        if rest.len() == before {
            for mut task in rest {
                task.parent_task_id = None;
                ordered.push(task);
            }
            break;
        }
        pending = rest;
    }
    ordered
}

impl Rebuilder<'_> {
    /// 文書へ届いていない手元の書き込みがあるか。あるまま作り直すと、その書き込みが消える
    ///
    /// 反映を諦めた変更は、同期の初めに直す（`automerge_sync::repair`）。直せなければ、直るまで作り直さない。
    /// 以前の版が付けた印では、取り込む前の時点が分からず直せないので、作り直しを優先する。
    async fn has_unapplied(
        &self,
        txn: &DatabaseTransaction,
        document_key: &str,
        doc_type: &DocumentType,
    ) -> Result<bool, RepositoryError> {
        let count = async |status| {
            self.processor
                .queue()
                .repository()
                .count_for_document_with_txn(txn, document_key, status)
                .await
        };
        if count(SyncQueueStatus::Pending).await? > 0 {
            return Ok(true);
        }
        if count(SyncQueueStatus::Failed).await? == 0 {
            return Ok(false);
        }
        let dir = self.documents.lock().await.base_path().to_path_buf();
        Ok(RebuildMark::new(&dir, doc_type).base().is_some())
    }

    /// プロジェクトの文書の内容で、SQLite のそのプロジェクトを作り直す
    pub(crate) async fn project(&self, project_id: &ProjectId) -> Result<Rebuild, RepositoryError> {
        let _pass = self.processor.hold().await;
        let documents = || Arc::clone(&self.documents);
        let projects = ProjectLocalAutomergeRepository::new_with_manager(documents()).await?;
        let Some(project) = projects.get_project(&project_id.to_string()).await? else {
            return Ok(Rebuild::Missing);
        };
        let task_lists = projects.get_task_lists(project_id).await?;
        let tags = projects.get_tags(project_id).await?;
        let tasks = projects.get_tasks(project_id).await?;
        let rules = RecurrenceRuleLocalAutomergeRepository::new_with_manager(documents())
            .await?
            .list_recurrence_rules(project_id)
            .await?;
        let task_tags = TaskTagLocalAutomergeRepository::new_with_manager(documents())
            .await?
            .find_all(project_id)
            .await?;
        let assignments = TaskAssignmentLocalAutomergeRepository::new_with_manager(documents())
            .await?
            .find_all(project_id)
            .await?;
        let recurrences = TaskRecurrenceLocalAutomergeRepository::new_with_manager(documents())
            .await?
            .find_all(project_id)
            .await?;

        let mut tag_ids: HashMap<TaskId, Vec<_>> = HashMap::new();
        for relation in task_tags.iter().filter(|relation| !relation.deleted) {
            tag_ids
                .entry(relation.task_id)
                .or_default()
                .push(relation.tag_id);
        }
        let live_tasks: Vec<Task> = tasks
            .into_iter()
            .filter(|task| !task.deleted)
            .map(|mut task| {
                task.tag_ids = tag_ids.remove(&task.id).unwrap_or_default();
                task
            })
            .collect();
        let live_task_ids: HashSet<TaskId> = live_tasks.iter().map(|task| task.id).collect();

        let sqlite = self.sqlite.read().await;
        let existing_lists = sqlite
            .task_lists()
            .find_ids_by_project_id(project_id)
            .await?;
        let existing_tags = sqlite.tags().find_ids_by_project_id(project_id).await?;
        let existing_tasks = sqlite.tasks().find_ids_by_project_id(project_id).await?;
        let rule_repository =
            RecurrenceRuleLocalSqliteRepository::new(sqlite.database_manager().clone());
        let db = sqlite.database_manager().read().await;
        let txn = db.begin().await?;
        if self
            .has_unapplied(
                &txn,
                &project_document_key(project_id),
                &DocumentType::Project(*project_id),
            )
            .await?
        {
            db.rollback(txn).await?;
            return Ok(Rebuild::Interrupted);
        }
        let now = Utc::now();
        let actor = project.updated_by;

        if project.deleted {
            sqlite.projects().delete_with_txn(&txn, project_id).await?;
            db.commit(txn).await?;
            return Ok(Rebuild::Done);
        }
        sqlite
            .projects()
            .save_with_txn(&txn, &project, &actor, &now)
            .await?;

        let live_lists: HashSet<_> = task_lists
            .iter()
            .filter(|list| !list.deleted)
            .map(|list| list.id)
            .collect();
        for list in task_lists.iter().filter(|list| !list.deleted) {
            sqlite
                .task_lists()
                .save_with_txn(&txn, project_id, list, &actor, &now)
                .await?;
        }
        let live_tags: HashSet<_> = tags
            .iter()
            .filter(|tag| !tag.deleted)
            .map(|tag| tag.id)
            .collect();
        for tag in tags.iter().filter(|tag| !tag.deleted) {
            sqlite
                .tags()
                .save_with_txn(&txn, project_id, tag, &actor, &now)
                .await?;
        }
        for rule in &rules {
            rule_repository
                .save_with_txn(&txn, project_id, rule, &actor, &now)
                .await?;
        }
        for task in parents_first(live_tasks) {
            sqlite
                .tasks()
                .save_with_txn(&txn, project_id, &task, &actor, &now)
                .await?;
            sqlite
                .task_assignments()
                .remove_all_by_task_id_with_txn(&txn, &task.id)
                .await?;
            sqlite
                .task_recurrences
                .remove_all_with_txn(&txn, project_id, &task.id)
                .await?;
        }
        for assignment in assignments
            .iter()
            .filter(|a| live_task_ids.contains(&a.task_id))
        {
            sqlite
                .task_assignments()
                .add_assignment_with_txn(&txn, project_id, &assignment.task_id, &assignment.user_id)
                .await?;
        }
        for recurrence in recurrences
            .iter()
            .filter(|r| live_task_ids.contains(&r.task_id))
        {
            sqlite
                .task_recurrences
                .add_with_txn(
                    &txn,
                    project_id,
                    &recurrence.task_id,
                    &recurrence.recurrence_rule_id,
                    &actor,
                    &now,
                )
                .await?;
        }

        // 相手の端末で消えたもの（Automerge で削除済み、または無い）を SQLite から消す。子から消す
        for id in existing_tasks
            .iter()
            .filter(|id| !live_task_ids.contains(id))
        {
            sqlite.tasks().delete_with_txn(&txn, project_id, id).await?;
        }
        for id in existing_tags.iter().filter(|id| !live_tags.contains(id)) {
            sqlite.tags().delete_with_txn(&txn, project_id, id).await?;
        }
        for id in existing_lists.iter().filter(|id| !live_lists.contains(id)) {
            sqlite
                .task_lists()
                .delete_with_txn(&txn, project_id, id)
                .await?;
        }
        db.commit(txn).await?;
        Ok(Rebuild::Done)
    }

    /// プロフィールの文書の内容で、SQLite のその②を作り直す
    pub(crate) async fn profile(&self, user_id: &UserId) -> Result<Rebuild, RepositoryError> {
        let _pass = self.processor.hold().await;
        let users =
            UserLocalAutomergeRepository::new_with_manager(Arc::clone(&self.documents)).await?;
        let Some(user) = users.get_user(&user_id.to_string()).await? else {
            return Ok(Rebuild::Missing);
        };
        let sqlite = self.sqlite.read().await;
        let db = sqlite.database_manager().read().await;
        let txn = db.begin().await?;
        if self
            .has_unapplied(
                &txn,
                &profile_document_key(user_id),
                &DocumentType::Profile(*user_id),
            )
            .await?
        {
            db.rollback(txn).await?;
            return Ok(Rebuild::Interrupted);
        }
        // 取り込んだ②とハンドルが重なる手元の別の②（以前の既定のハンドル `local_user`）は、ハンドルをずらす
        if let Some(mut other) = sqlite.users().find_by_handle_id(&user.handle_id).await?
            && other.id != user.id
        {
            other.handle_id = format!("{}_{}", other.handle_id, &other.id.to_string()[..8]);
            sqlite
                .users()
                .save_with_txn(&txn, &other, &other.id, &Utc::now())
                .await?;
        }
        sqlite
            .users()
            .save_with_txn(&txn, &user, user_id, &Utc::now())
            .await?;
        db.commit(txn).await?;
        Ok(Rebuild::Done)
    }

    /// 個人設定の文書の内容で、SQLite のその②のタグのピン留めを作り直す
    pub(crate) async fn preferences(&self, user_id: &UserId) -> Result<Rebuild, RepositoryError> {
        let _pass = self.processor.hold().await;
        let bookmarks =
            TagBookmarkLocalAutomergeRepository::new_with_manager(Arc::clone(&self.documents))
                .await?
                .find_by_user(user_id)
                .await?;
        let sqlite = self.sqlite.read().await;
        let existing = sqlite.tag_bookmarks().find_by_user(user_id).await?;
        let db = sqlite.database_manager().read().await;
        let txn = db.begin().await?;
        if self
            .has_unapplied(
                &txn,
                &preferences_document_key(user_id),
                &DocumentType::Preferences(*user_id),
            )
            .await?
        {
            db.rollback(txn).await?;
            return Ok(Rebuild::Interrupted);
        }
        for bookmark in &existing {
            sqlite
                .tag_bookmarks()
                .delete_with_txn(&txn, &bookmark.id)
                .await?;
        }
        for bookmark in &bookmarks {
            // 相手の端末にしか無いプロジェクトのタグ（まだ取り込んでいない）は飛ばす
            if let Err(error) = sqlite.tag_bookmarks().create_with_txn(&txn, bookmark).await {
                tracing::warn!(%error, tag_id = %bookmark.tag_id, "skipped a pinned tag whose tag is not here yet");
            }
        }
        db.commit(txn).await?;
        Ok(Rebuild::Done)
    }
}
