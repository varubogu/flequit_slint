//! 変更を Automerge ドキュメントへ適用する
//!
//! ワーカーはキューの行を少なくとも 1 回適用する（適用後・`processed` 更新前に
//! 終了すると、次回起動時にもう一度適用する）。そのため適用は冪等でなければならない。
//! 保存は全体の上書き、削除・関連の解除は「すでに無い」を成功として扱う。

use std::sync::Arc;

use tokio::sync::Mutex;

use flequit_automerge::DocumentType;
use flequit_infrastructure_automerge::infrastructure::accounts::account::AccountLocalAutomergeRepository;
use flequit_infrastructure_automerge::infrastructure::document::Document;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentManager;
use flequit_infrastructure_automerge::infrastructure::signing::SigningState;
use flequit_infrastructure_automerge::infrastructure::task_projects::{
    project::ProjectLocalAutomergeRepository,
    recurrence_rule::RecurrenceRuleLocalAutomergeRepository, tag::TagLocalAutomergeRepository,
    task::TaskLocalAutomergeRepository, task_assignments::TaskAssignmentLocalAutomergeRepository,
    task_list::TaskListLocalAutomergeRepository,
    task_recurrence::TaskRecurrenceLocalAutomergeRepository,
    task_tag::TaskTagLocalAutomergeRepository,
};
use flequit_infrastructure_automerge::infrastructure::user_preferences::tag_bookmark::TagBookmarkLocalAutomergeRepository;
use flequit_infrastructure_automerge::infrastructure::users::user::UserLocalAutomergeRepository;
use flequit_repository::RepositoryError;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_repository::repositories::project_relation_repository_trait::ProjectRelationRepository;
use flequit_repository::repositories::project_repository_trait::ProjectRepository;

use flequit_model::types::id_types::TaskId;

use super::change::{
    AutomergeChange, LegacySubTask, ProjectChange, RelationChange, RootChange, TagBookmarkChange,
    TrashChange,
};

/// 変更の適用先になる Automerge リポジトリ一式
///
/// 統合リポジトリと同じ `DocumentManager` を共有する。読み取り（ゴミ箱からの復元時の
/// 削除済みデータの取得）と書き込みが同じドキュメントを見るため。
#[derive(Debug)]
pub struct AutomergeSyncTargets {
    accounts: AccountLocalAutomergeRepository,
    users: UserLocalAutomergeRepository,
    projects: ProjectLocalAutomergeRepository,
    task_lists: TaskListLocalAutomergeRepository,
    tasks: TaskLocalAutomergeRepository,
    tags: TagLocalAutomergeRepository,
    recurrence_rules: RecurrenceRuleLocalAutomergeRepository,
    task_tags: TaskTagLocalAutomergeRepository,
    task_assignments: TaskAssignmentLocalAutomergeRepository,
    task_recurrences: TaskRecurrenceLocalAutomergeRepository,
    tag_bookmarks: TagBookmarkLocalAutomergeRepository,
    document_manager: Arc<Mutex<DocumentManager>>,
    /// 反映した変更に署名する鍵（アプリが有効にするまでは何もしない）
    signing: SigningState,
}

impl AutomergeSyncTargets {
    pub async fn new(
        document_manager: Arc<Mutex<DocumentManager>>,
    ) -> Result<Self, RepositoryError> {
        let manager = || Arc::clone(&document_manager);
        Ok(Self {
            accounts: AccountLocalAutomergeRepository::new_with_manager(manager()).await?,
            users: UserLocalAutomergeRepository::new_with_manager(manager()).await?,
            projects: ProjectLocalAutomergeRepository::new_with_manager(manager()).await?,
            task_lists: TaskListLocalAutomergeRepository::new_with_manager(manager()).await?,
            tasks: TaskLocalAutomergeRepository::new_with_manager(manager()).await?,
            tags: TagLocalAutomergeRepository::new_with_manager(manager()).await?,
            recurrence_rules: RecurrenceRuleLocalAutomergeRepository::new_with_manager(manager())
                .await?,
            task_tags: TaskTagLocalAutomergeRepository::new_with_manager(manager()).await?,
            task_assignments: TaskAssignmentLocalAutomergeRepository::new_with_manager(manager())
                .await?,
            task_recurrences: TaskRecurrenceLocalAutomergeRepository::new_with_manager(manager())
                .await?,
            tag_bookmarks: TagBookmarkLocalAutomergeRepository::new_with_manager(manager()).await?,
            signing: SigningState::default(),
            document_manager,
        })
    }

    /// 反映した変更に署名する鍵の状態。アプリが端末鍵を読み込んだら有効にする
    pub fn signing(&self) -> &SigningState {
        &self.signing
    }

    /// ゴミ箱からの復元で削除済みデータを読むためのプロジェクトリポジトリ
    pub fn projects(&self) -> &ProjectLocalAutomergeRepository {
        &self.projects
    }

    /// 1 件の変更を適用する
    ///
    /// プロジェクトのドキュメントへ書く前に、旧形式のサブタスクをタスクへ移す。
    /// 旧形式の行（`sub_task` 系）はその後に、移した先のタスクへの操作として当てる。
    /// 署名する文書への変更なら、反映の前後の差（この反映で作った変更）に署名する
    /// （`docs/ja/develop/design/data/change-signatures.md`「書くとき」）。
    pub async fn apply(&self, change: &AutomergeChange) -> Result<(), RepositoryError> {
        let document = match (self.signing.key(), signed_document_type(change)) {
            (Some(_), Some(doc_type)) => Some(
                self.document_manager
                    .lock()
                    .await
                    .get_or_create(&doc_type)
                    .await?,
            ),
            _ => None,
        };
        let before = document
            .as_ref()
            .and_then(|document| self.signing.before_apply(document));
        self.apply_unsigned(change).await?;
        if let Some(document) = &document {
            self.signing.after_apply(document, before);
        }
        Ok(())
    }

    /// 文書。無ければ空の文書を作る
    pub async fn document(&self, doc_type: &DocumentType) -> Result<Document, RepositoryError> {
        Ok(self
            .document_manager
            .lock()
            .await
            .get_or_create(doc_type)
            .await?)
    }

    /// `write` で文書へ直接書いた変更に署名する。`write` が失敗しても、途中まで書いた分に署名する
    pub(super) async fn sign_written<T>(
        &self,
        document: &Document,
        write: impl Future<Output = Result<T, RepositoryError>>,
    ) -> Result<T, RepositoryError> {
        let before = self.signing.before_apply(document);
        let result = write.await;
        self.signing.after_apply(document, before);
        result
    }

    pub(super) fn accounts(&self) -> &AccountLocalAutomergeRepository {
        &self.accounts
    }

    async fn apply_unsigned(&self, change: &AutomergeChange) -> Result<(), RepositoryError> {
        if let Some(project_id) = change.project_id() {
            self.projects.migrate_legacy_subtasks(&project_id).await?;
        }
        match change {
            AutomergeChange::Account(change) => apply_root(&self.accounts, change).await,
            AutomergeChange::User(change) => apply_root(&self.users, change).await,
            AutomergeChange::Project(change) => apply_root(&self.projects, change).await,
            AutomergeChange::TaskList(change) => apply_project(&self.task_lists, change).await,
            AutomergeChange::Task(change) => apply_project(&self.tasks, change.as_ref()).await,
            AutomergeChange::SubTask(change) => self.apply_legacy_subtask(change).await,
            AutomergeChange::Tag(change) => apply_project(&self.tags, change).await,
            AutomergeChange::RecurrenceRule(change) => {
                apply_project(&self.recurrence_rules, change).await
            }
            AutomergeChange::TaskTag(RelationChange::RemoveAllByChild {
                project_id,
                child_id,
            }) => {
                self.task_tags
                    .remove_all_relations_by_tag_id(project_id, child_id)
                    .await
            }
            AutomergeChange::TaskTag(change) => apply_relation(&self.task_tags, change).await,
            AutomergeChange::SubTaskTag(RelationChange::RemoveAllByChild {
                project_id,
                child_id,
            }) => {
                self.task_tags
                    .remove_all_relations_by_tag_id(project_id, child_id)
                    .await
            }
            AutomergeChange::SubTaskTag(change) => apply_relation(&self.task_tags, change).await,
            AutomergeChange::TaskAssignment(change) => {
                apply_relation(&self.task_assignments, change).await
            }
            AutomergeChange::SubTaskAssignment(change) => {
                apply_relation(&self.task_assignments, change).await
            }
            AutomergeChange::TaskRecurrence(change) => {
                apply_relation(&self.task_recurrences, change).await
            }
            // サブタスクは繰り返しを持たない。旧形式の関連も UI から書いていなかった
            AutomergeChange::SubTaskRecurrence(_) => Ok(()),
            AutomergeChange::TagBookmark(change) => self.apply_tag_bookmark(change).await,
            AutomergeChange::Trash(change) => self.apply_trash(change).await,
        }
    }

    /// 旧形式のサブタスクの保存・削除を、親を持つタスクの保存・削除として当てる
    async fn apply_legacy_subtask(
        &self,
        change: &ProjectChange<LegacySubTask, TaskId>,
    ) -> Result<(), RepositoryError> {
        let change = match change {
            ProjectChange::Save {
                project_id,
                entity,
                user_id,
                timestamp,
            } => ProjectChange::Save {
                project_id: *project_id,
                entity: entity.clone().into_task(*project_id),
                user_id: *user_id,
                timestamp: *timestamp,
            },
            ProjectChange::Delete { project_id, id } => ProjectChange::Delete {
                project_id: *project_id,
                id: *id,
            },
        };
        apply_project(&self.tasks, &change).await
    }

    async fn apply_tag_bookmark(&self, change: &TagBookmarkChange) -> Result<(), RepositoryError> {
        match change {
            TagBookmarkChange::Create { bookmark } => self.tag_bookmarks.create(bookmark).await,
            TagBookmarkChange::Update { bookmark } => self.tag_bookmarks.update(bookmark).await,
            TagBookmarkChange::Delete {
                user_id,
                project_id,
                tag_id,
            } => ignore_missing(self.tag_bookmarks.delete(user_id, project_id, tag_id).await),
        }
    }

    async fn apply_trash(&self, change: &TrashChange) -> Result<(), RepositoryError> {
        let projects = &self.projects;
        match change {
            TrashChange::DeleteProject {
                project_id,
                user_id,
                timestamp,
            } => {
                projects
                    .mark_all_tasks_deleted(project_id, user_id, timestamp)
                    .await?;
                projects
                    .mark_all_tags_deleted(project_id, user_id, timestamp)
                    .await?;
                projects
                    .mark_all_task_lists_deleted(project_id, user_id, timestamp)
                    .await?;
                projects
                    .mark_project_deleted(project_id, user_id, timestamp)
                    .await
            }
            TrashChange::DeleteTaskList {
                project_id,
                task_list_id,
                user_id,
                timestamp,
            } => {
                projects
                    .mark_task_list_deleted(project_id, task_list_id, user_id, timestamp)
                    .await
            }
            TrashChange::DeleteTask {
                project_id,
                task_id,
                user_id,
                timestamp,
            } => {
                projects
                    .mark_task_deleted(project_id, task_id, user_id, timestamp)
                    .await
            }
            TrashChange::DeleteTag {
                project_id,
                tag_id,
                user_id,
                timestamp,
            } => {
                projects
                    .mark_tag_deleted(project_id, tag_id, user_id, timestamp)
                    .await
            }
            // 復元は「削除済みでない」を InvalidOperation で返す。
            // 2 回目の適用ではすでに戻っているので成功として扱う。
            TrashChange::RestoreProject {
                project_id,
                user_id,
                timestamp,
            } => {
                ignore_already_restored(
                    projects
                        .restore_project(project_id, user_id, timestamp)
                        .await,
                )?;
                projects
                    .restore_all_task_lists(project_id, user_id, timestamp)
                    .await?;
                projects
                    .restore_all_tags(project_id, user_id, timestamp)
                    .await?;
                projects
                    .restore_all_tasks(project_id, user_id, timestamp)
                    .await
            }
            TrashChange::RestoreTaskList {
                project_id,
                task_list_id,
                user_id,
                timestamp,
            } => ignore_already_restored(
                projects
                    .restore_task_list(project_id, task_list_id, user_id, timestamp)
                    .await,
            ),
            TrashChange::RestoreTask {
                project_id,
                task_id,
                user_id,
                timestamp,
            } => ignore_already_restored(
                projects
                    .restore_task(project_id, task_id, user_id, timestamp)
                    .await,
            ),
            TrashChange::RestoreTag {
                project_id,
                tag_id,
                user_id,
                timestamp,
            } => ignore_already_restored(
                projects
                    .restore_tag(project_id, tag_id, user_id, timestamp)
                    .await,
            ),
        }
    }
}

async fn apply_root<T, Id, R>(
    repository: &R,
    change: &RootChange<T, Id>,
) -> Result<(), RepositoryError>
where
    T: Send + Sync,
    Id: Send + Sync,
    R: Repository<T, Id>,
{
    match change {
        RootChange::Save {
            entity,
            user_id,
            timestamp,
        } => repository.save(entity, user_id, timestamp).await,
        RootChange::Delete { id } => ignore_missing(repository.delete(id).await),
    }
}

async fn apply_project<T, Id, R>(
    repository: &R,
    change: &ProjectChange<T, Id>,
) -> Result<(), RepositoryError>
where
    T: Send + Sync,
    Id: Send + Sync,
    R: ProjectRepository<T, Id>,
{
    match change {
        ProjectChange::Save {
            project_id,
            entity,
            user_id,
            timestamp,
        } => {
            repository
                .save(project_id, entity, user_id, timestamp)
                .await
        }
        ProjectChange::Delete { project_id, id } => {
            ignore_missing(repository.delete(project_id, id).await)
        }
    }
}

async fn apply_relation<T, P, C, R>(
    repository: &R,
    change: &RelationChange<P, C>,
) -> Result<(), RepositoryError>
where
    T: Send + Sync,
    P: Send + Sync,
    C: Send + Sync,
    R: ProjectRelationRepository<T, P, C>,
{
    match change {
        RelationChange::Add {
            project_id,
            parent_id,
            child_id,
            user_id,
            timestamp,
        } => {
            repository
                .add(project_id, parent_id, child_id, user_id, timestamp)
                .await
        }
        RelationChange::Remove {
            project_id,
            parent_id,
            child_id,
        } => ignore_missing(repository.remove(project_id, parent_id, child_id).await),
        RelationChange::RemoveAll {
            project_id,
            parent_id,
        } => ignore_missing(repository.remove_all(project_id, parent_id).await),
        RelationChange::RemoveAllByChild { .. } => Err(RepositoryError::InvalidOperation(
            "removing relations by child is only supported for tags".to_string(),
        )),
    }
}

/// 消す対象がすでに無いのは、前回の適用が済んでいるか、もともと無かったかのどちらか。
/// どちらも Automerge の状態としては目的どおりなので成功とする
fn ignore_missing(result: Result<(), RepositoryError>) -> Result<(), RepositoryError> {
    match result {
        Err(RepositoryError::NotFound(_)) => Ok(()),
        other => other,
    }
}

fn ignore_already_restored(result: Result<(), RepositoryError>) -> Result<(), RepositoryError> {
    match result {
        Err(RepositoryError::InvalidOperation(_)) => Ok(()),
        other => other,
    }
}

/// 再試行しても結果が変わらないエラーか
///
/// 入力（ペイロード）そのものに原因があるものは待っても直らないので、
/// すぐに `failed` にして同じドキュメントの後続の変更を進める。
pub fn is_permanent(error: &RepositoryError) -> bool {
    matches!(
        error,
        RepositoryError::InvalidOperation(_)
            | RepositoryError::ValidationError(_)
            | RepositoryError::SerializationError(_)
            | RepositoryError::ConversionError(_)
            | RepositoryError::Conversion(_)
    )
}

/// 変更の反映先の文書。署名しない文書（①）は `None`
fn signed_document_type(change: &AutomergeChange) -> Option<DocumentType> {
    if let Some(project_id) = change.project_id() {
        return Some(DocumentType::Project(project_id));
    }
    match change {
        AutomergeChange::User(RootChange::Save { entity, .. }) => {
            Some(DocumentType::Profile(entity.id))
        }
        AutomergeChange::User(RootChange::Delete { id }) => Some(DocumentType::Profile(*id)),
        AutomergeChange::TagBookmark(change) => Some(DocumentType::Preferences(*change.user_id())),
        _ => None,
    }
}
