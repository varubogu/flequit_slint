//! 反映を諦めた変更（`failed`）を、SQLite の今の内容で直す
//!
//! 後の変更が反映済みの行は、戻すと Automerge を古い内容へ巻き戻すので再投入できない。行の変更を当てる
//! 代わりに、文書を SQLite の今の内容に合わせ、行を片付ける。書くのは違うところだけで、ふだんの反映と同じく
//! 署名するので、ほかの端末や共有している人にも普通の変更として届く。
//!
//! 設計: `docs/ja/develop/design/data/automerge-sync-queue.md`「保存済みの内容で直す」

use std::collections::HashSet;

use chrono::Utc;
use flequit_core::ports::infrastructure_repositories::SyncRepairReport;
use flequit_infrastructure_automerge::errors::automerge_error::AutomergeError;
use flequit_infrastructure_automerge::infrastructure::document::Document;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::infrastructure::draft::Draft;
use flequit_infrastructure_automerge::infrastructure::mirror::ProjectSnapshot;
use flequit_infrastructure_automerge::signatures::ChangeHash;
use flequit_infrastructure_sqlite::infrastructure::local_sqlite_repositories::LocalSqliteRepositories;
use flequit_infrastructure_sqlite::infrastructure::task_projects::recurrence_rule::RecurrenceRuleLocalSqliteRepository;
use flequit_model::models::accounts::account::Account;
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{ProjectId, TagId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_repository::repositories::project_relation_repository_trait::ProjectRelationRepository;
use flequit_repository::repositories::project_repository_trait::ProjectRepository;
use flequit_types::errors::repository_error::RepositoryError;
use tokio::sync::{MutexGuard, RwLock};

use super::change::{
    ACCOUNT_DOCUMENT_KEY, AutomergeChange, RootChange, preferences_document_key,
    profile_document_key, project_document_key,
};
use super::worker::AutomergeSyncProcessor;
use crate::folder_sync::RebuildMark;

/// 読んでいる間に新しい書き込みが入ったときに、読み直す回数
const MAX_READS: usize = 5;

/// 直す文書
#[derive(Debug, Clone, Copy)]
enum Target {
    Account,
    Project(ProjectId),
    Profile(UserId),
    Preferences(UserId),
}

/// SQLite の今の内容
enum Saved {
    Accounts(Vec<Account>),
    Project(Option<Box<ProjectSnapshot>>),
    Profile(UserId, Option<Box<User>>),
    Preferences(Vec<TagBookmark>, HashSet<(ProjectId, TagId)>),
}

impl Target {
    fn parse(document_key: &str) -> Option<Self> {
        if document_key == ACCOUNT_DOCUMENT_KEY {
            return Some(Self::Account);
        }
        let (kind, id) = document_key.split_once(':')?;
        let target = match kind {
            "project" => Self::Project(ProjectId::try_from_str(id).ok()?),
            "profile" => Self::Profile(UserId::try_from_str(id).ok()?),
            "preferences" => Self::Preferences(UserId::try_from_str(id).ok()?),
            _ => return None,
        };
        (target.key() == document_key).then_some(target)
    }

    fn key(&self) -> String {
        match self {
            Self::Account => ACCOUNT_DOCUMENT_KEY.to_string(),
            Self::Project(id) => project_document_key(id),
            Self::Profile(id) => profile_document_key(id),
            Self::Preferences(id) => preferences_document_key(id),
        }
    }

    fn doc_type(&self) -> Option<DocumentType> {
        match self {
            Self::Account => None,
            Self::Project(id) => Some(DocumentType::Project(*id)),
            Self::Profile(id) => Some(DocumentType::Profile(*id)),
            Self::Preferences(id) => Some(DocumentType::Preferences(*id)),
        }
    }
}

impl AutomergeSyncProcessor {
    /// `failed` の行のある文書を、SQLite の今の内容に合わせる
    ///
    /// 直せない文書があっても、残りを続ける。
    pub async fn repair_failed(
        &self,
        sqlite: &RwLock<LocalSqliteRepositories>,
    ) -> Result<SyncRepairReport, RepositoryError> {
        let mut report = SyncRepairReport::default();
        for document_key in self.queue().repository().find_failed_documents().await? {
            match self.repair_document(&document_key, sqlite).await {
                Ok(resolved) => {
                    tracing::info!(document = %document_key, resolved, "matched an Automerge document to the saved data");
                    report.repaired.push(document_key);
                }
                Err(error) => {
                    tracing::warn!(document = %document_key, %error, "could not match an Automerge document to the saved data");
                    report.not_repaired.push(document_key);
                }
            }
        }
        Ok(report)
    }

    /// 1 つの文書を直し、片付けた行の数を返す
    async fn repair_document(
        &self,
        document_key: &str,
        sqlite: &RwLock<LocalSqliteRepositories>,
    ) -> Result<u64, RepositoryError> {
        let target = Target::parse(document_key).ok_or_else(|| {
            RepositoryError::InvalidOperation(format!("unknown document {document_key}"))
        })?;
        let pass = self.hold().await;
        let document = match target.doc_type() {
            Some(doc_type) => Some(self.targets().document(&doc_type).await?),
            None => None,
        };
        if let (Target::Project(id), Some(document)) = (&target, &document) {
            self.targets()
                .sign_written(document, async {
                    self.targets().projects().migrate_legacy_subtasks(id).await
                })
                .await?;
        }
        for _ in 0..MAX_READS {
            // 残っている行を後から当てると、直した内容を古い内容へ戻してしまう
            let last_id = self.apply_all_pending(document_key, &pass).await?;
            let base = document.as_ref().map(base_of).transpose()?;
            let saved = read_saved(&target, sqlite).await?;
            // 書き込みは必ず行を足す。読んでいる間に増えていたら、書き込みの途中を読んだかもしれない
            if self
                .queue()
                .repository()
                .last_id_for_document(document_key)
                .await?
                != last_id
            {
                continue;
            }
            match (saved, &document, base) {
                (Saved::Accounts(accounts), ..) => self.mirror_accounts(accounts).await?,
                (saved, Some(document), Some(base)) => {
                    let author = self.author(&target, document_key, sqlite).await?;
                    self.targets()
                        .sign_written(document, async {
                            Ok(document.write_at(&base, author, |draft| mirror(draft, &saved))?)
                        })
                        .await?;
                }
                _ => unreachable!("only the account document is written without a base"),
            }
            return self
                .queue()
                .repository()
                .resolve_failed(document_key, last_id, Utc::now())
                .await;
        }
        Err(RepositoryError::InvalidOperation(format!(
            "{document_key} kept changing while it was read"
        )))
    }

    /// 文書への未反映の行をすべて当て、最後の行の ID を返す
    async fn apply_all_pending(
        &self,
        document_key: &str,
        pass: &MutexGuard<'_, ()>,
    ) -> Result<i64, RepositoryError> {
        let repository = self.queue().repository();
        loop {
            let last_id = repository.last_id_for_document(document_key).await?;
            let report = self.process_pending_held(pass).await?;
            if report.pending_documents.contains(document_key) {
                return Err(RepositoryError::AutomergeError(format!(
                    "Automerge document {document_key} has changes that are waiting to be retried"
                )));
            }
            if repository.last_id_for_document(document_key).await? == last_id {
                return Ok(last_id);
            }
        }
    }

    /// 直した変更を書いたことにする②。諦めた変更を書いた②にする
    ///
    /// この端末の鍵で署名するので、ほかの人の名前で書くと、ほかの端末が受け取らない。
    async fn author(
        &self,
        target: &Target,
        document_key: &str,
        sqlite: &RwLock<LocalSqliteRepositories>,
    ) -> Result<UserId, RepositoryError> {
        if let Target::Profile(user) | Target::Preferences(user) = target {
            return Ok(*user);
        }
        let payloads = self
            .queue()
            .repository()
            .find_failed_payloads(document_key)
            .await?;
        let author = payloads
            .iter()
            .filter_map(|payload| serde_json::from_str::<AutomergeChange>(payload).ok())
            .find_map(|change| change.author());
        if let Some(author) = author {
            return Ok(author);
        }
        // 読めない行や、書いた人を記録しない種類だけのときは、この端末の既定の②にする
        let accounts = sqlite.read().await.accounts().find_all().await?;
        accounts
            .iter()
            .find_map(|account| account.primary_user())
            .map(|user| user.user_id)
            .ok_or_else(|| {
                RepositoryError::InvalidOperation(format!(
                    "nobody is known to have changed {document_key}"
                ))
            })
    }

    /// アカウントの文書は端末に閉じていて署名しないので、ふだんの反映と同じ操作で合わせる
    async fn mirror_accounts(&self, accounts: Vec<Account>) -> Result<(), RepositoryError> {
        let saved: HashSet<_> = accounts.iter().map(|account| account.id).collect();
        for account in self.targets().accounts().find_all().await? {
            if !saved.contains(&account.id) {
                self.targets()
                    .apply(&AutomergeChange::Account(RootChange::Delete {
                        id: account.id,
                    }))
                    .await?;
            }
        }
        for account in accounts {
            self.targets()
                .apply(&AutomergeChange::Account(RootChange::Save {
                    user_id: account.user_id,
                    timestamp: account.updated_at,
                    entity: account,
                }))
                .await?;
        }
        Ok(())
    }
}

/// 文書のうち、SQLite にも入っているはずの時点
///
/// ほかの端末の変更を取り込み、まだ SQLite を作り直していなければ、取り込む前の時点。今の内容と比べると、
/// 取り込んだ変更を取り消してしまう。
fn base_of(document: &Document) -> Result<Vec<ChangeHash>, RepositoryError> {
    // 印は取り込む前に付くので、先頭を先に読めば、取り込んだ変更を見落とさない
    let heads = document.heads();
    let mark = RebuildMark::new(&document.base_path, &document.doc_type);
    if !mark.is_set() {
        return Ok(heads);
    }
    mark.base().ok_or_else(|| {
        RepositoryError::InvalidOperation(
            "changes from another device have to be shown first".to_string(),
        )
    })
}

fn mirror(draft: &mut Draft<'_>, saved: &Saved) -> Result<(), AutomergeError> {
    match saved {
        Saved::Project(snapshot) => draft.mirror_project(snapshot.as_deref(), Utc::now()),
        Saved::Profile(id, user) => draft.mirror_user(id, user.as_deref()),
        Saved::Preferences(bookmarks, tags) => draft.mirror_tag_bookmarks(bookmarks, tags),
        Saved::Accounts(_) => Ok(()),
    }
}

async fn read_saved(
    target: &Target,
    sqlite: &RwLock<LocalSqliteRepositories>,
) -> Result<Saved, RepositoryError> {
    let sqlite = sqlite.read().await;
    Ok(match target {
        Target::Account => Saved::Accounts(sqlite.accounts().find_all().await?),
        Target::Project(id) => Saved::Project(read_project(&sqlite, id).await?.map(Box::new)),
        Target::Profile(id) => {
            Saved::Profile(*id, sqlite.users().find_by_id(id).await?.map(Box::new))
        }
        Target::Preferences(id) => {
            let mut tags = HashSet::new();
            for project in sqlite.projects().find_all().await? {
                let ids = sqlite.tags().find_ids_by_project_id(&project.id).await?;
                tags.extend(ids.into_iter().map(|tag| (project.id, tag)));
            }
            Saved::Preferences(sqlite.tag_bookmarks().find_by_user(id).await?, tags)
        }
    })
}

async fn read_project(
    sqlite: &LocalSqliteRepositories,
    id: &ProjectId,
) -> Result<Option<ProjectSnapshot>, RepositoryError> {
    let Some(project) = sqlite.projects().find_by_id(id).await? else {
        return Ok(None);
    };
    // 一覧（`find_all`）はアーカイブしたものを省くので、ID で引く
    let mut task_lists = Vec::new();
    for list in sqlite.task_lists().find_ids_by_project_id(id).await? {
        task_lists.extend(sqlite.task_lists().find_by_id(id, &list).await?);
    }
    let mut tasks = Vec::new();
    for task in sqlite.tasks().find_ids_by_project_id(id).await? {
        tasks.extend(sqlite.tasks().find_by_id(id, &task).await?);
    }
    let mut assignments = Vec::new();
    for task in &tasks {
        let users = sqlite
            .task_assignments()
            .find_user_ids_by_task_id(&task.id)
            .await?;
        assignments.extend(users.into_iter().map(|user| (task.id, user)));
    }
    let recurrences = sqlite.task_recurrences.find_all(id).await?;
    Ok(Some(ProjectSnapshot {
        project,
        task_lists,
        tags: sqlite.tags().find_all(id).await?,
        tasks,
        recurrence_rules: RecurrenceRuleLocalSqliteRepository::new(
            sqlite.database_manager().clone(),
        )
        .find_all(id)
        .await?,
        assignments,
        recurrences: recurrences
            .into_iter()
            .map(|relation| (relation.task_id, relation.recurrence_rule_id))
            .collect(),
    }))
}
