//! Automerge 同期キューの統合テスト
//!
//! 実際の SQLite と Automerge を `.tmp/tests` 配下に作り、書き込みが
//! 「SQLite + キュー」で確定し、Automerge へはキュー経由でだけ届くことを確かめる。

use std::error::Error;
use std::time::Duration;

use chrono::{DateTime, Utc};
use flequit_core::facades::{recurrence_facades, task_facades};
use flequit_core::ports::infrastructure_repositories::{
    ProjectWrite, SyncDiagnosticsPort, SyncQueueSummary, SyncRepairReport, SyncRequeueReport,
    TagBookmarkRepositoryPort, TransactionalDeletionPort, TransactionalRestorePort,
    TransactionalWritePort,
};
use flequit_infrastructure::automerge_sync::worker::backoff_after;
use flequit_infrastructure::automerge_sync::{AutomergeChange, ProjectChange, TrashChange};
use flequit_infrastructure::{InfrastructureRepositories, UnifiedConfig};
use flequit_infrastructure_automerge::infrastructure::document::Document;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_sqlite::infrastructure::automerge_sync_queue::NewSyncQueueEntry;
use flequit_infrastructure_sqlite::models::automerge_sync_queue::SyncQueueStatus;
use flequit_model::models::task_projects::{
    project::Project,
    recurrence_rule::RecurrenceRule,
    tag::Tag,
    task::{PartialTask, Task},
    task_list::TaskList,
};
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::models::users::user::User;
use flequit_model::types::datetime_calendar_types::{DayOfWeek, RecurrenceUnit};
use flequit_model::types::id_types::{
    ProjectId, RecurrenceRuleId, TagBookmarkId, TagId, TaskId, TaskListId, UserId,
};
use flequit_model::types::project_types::ProjectStatus;
use flequit_model::types::task_types::TaskStatus;
use flequit_repository::project_repository_trait::ProjectRepository;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_repository::repositories::project_relation_repository_trait::ProjectRelationRepository;
use flequit_testing::TestPathGenerator;
use flequit_types::errors::repository_error::RepositoryError;

type TestResult = Result<(), Box<dyn Error>>;

async fn setup(case: &str) -> Result<InfrastructureRepositories, Box<dyn Error>> {
    let dir = TestPathGenerator::generate_test_dir(file!(), case);
    std::fs::create_dir_all(&dir)?;
    setup_in(&dir).await
}

/// `dir` のストレージを開く。同じ `dir` で開き直すと前回の内容が読める
async fn setup_in(dir: &std::path::Path) -> Result<InfrastructureRepositories, Box<dyn Error>> {
    let automerge_dir = TestPathGenerator::create_automerge_dir(dir)?;
    let config = UnifiedConfig::new(true, true, true)
        .with_storage_paths(dir.join("flequit.sqlite"), automerge_dir);
    InfrastructureRepositories::setup_with_sqlite_and_automerge(config).await
}

async fn count(repositories: &InfrastructureRepositories, status: SyncQueueStatus) -> u64 {
    repositories
        .automerge_sync()
        .expect("SQLite and Automerge are both enabled")
        .queue()
        .repository()
        .count_by_status(status)
        .await
        .expect("queue is readable")
}

struct Fixture {
    project: Project,
    task_list: TaskList,
    task: Task,
    user_id: UserId,
    timestamp: DateTime<Utc>,
}

fn fixture() -> Fixture {
    let user_id = UserId::new();
    let timestamp = Utc::now();
    let project_id = ProjectId::new();
    let task_list_id = TaskListId::new();
    Fixture {
        project: Project {
            id: project_id,
            name: "同期キュー".to_string(),
            description: None,
            color: None,
            order_index: 0,
            is_archived: false,
            status: Some(ProjectStatus::Active),
            owner_id: Some(user_id),
            created_at: timestamp,
            updated_at: timestamp,
            deleted: false,
            updated_by: user_id,
        },
        task_list: TaskList {
            id: task_list_id,
            project_id,
            name: "リスト".to_string(),
            description: None,
            color: None,
            order_index: 0,
            is_archived: false,
            created_at: timestamp,
            updated_at: timestamp,
            deleted: false,
            updated_by: user_id,
        },
        task: Task {
            id: TaskId::new(),
            project_id,
            list_id: Some(task_list_id),
            parent_task_id: None,
            title: "タスク".to_string(),
            reminders: vec![],
            description: None,
            status: TaskStatus::NotStarted,
            priority: 0,
            plan_start_date: None,
            plan_end_date: None,
            do_start_date: None,
            do_end_date: None,
            series_id: None,
            is_habit: false,
            is_range_date: None,
            recurrence_rule: None,
            assigned_user_ids: vec![],
            tag_ids: vec![],
            order_index: 0,
            is_archived: false,
            created_at: timestamp,
            updated_at: timestamp,
            deleted: false,
            updated_by: user_id,
        },
        user_id,
        timestamp,
    }
}

async fn save_fixture(repositories: &InfrastructureRepositories, f: &Fixture) -> TestResult {
    let project_id = f.project.id;
    repositories
        .projects
        .save(&f.project, &f.user_id, &f.timestamp)
        .await?;
    repositories
        .task_lists
        .save(&project_id, &f.task_list, &f.user_id, &f.timestamp)
        .await?;
    repositories
        .tasks
        .save(&project_id, &f.task, &f.user_id, &f.timestamp)
        .await?;
    Ok(())
}

fn task_save(project_id: ProjectId) -> AutomergeChange {
    let mut task = fixture().task;
    task.project_id = project_id;
    AutomergeChange::Task(Box::new(ProjectChange::Save {
        project_id,
        entity: task,
        user_id: UserId::new(),
        timestamp: Utc::now(),
    }))
}

/// Automerge にプロジェクトが無いので、再試行しても当面は失敗し続ける変更
fn delete_in_missing_project(project_id: ProjectId) -> AutomergeChange {
    AutomergeChange::Trash(TrashChange::DeleteTask {
        project_id,
        task_id: TaskId::new(),
        user_id: UserId::new(),
        timestamp: Utc::now(),
    })
}

async fn enqueue(
    repositories: &InfrastructureRepositories,
    changes: Vec<AutomergeChange>,
) -> TestResult {
    let queue = repositories.automerge_sync().unwrap().queue();
    let txn = queue.begin(changes).await?;
    txn.finish(Ok(())).await?;
    Ok(())
}

#[tokio::test]
async fn a_write_commits_to_sqlite_and_reaches_automerge_only_through_the_queue() -> TestResult {
    let repositories = setup("a_write_commits_to_sqlite").await?;
    let f = fixture();
    let project_id = f.project.id;

    save_fixture(&repositories, &f).await?;

    // SQLite には確定している
    assert!(
        repositories
            .tasks
            .find_by_id(&project_id, &f.task.id)
            .await?
            .is_some()
    );
    // Automerge にはまだ無く、キューに 3 件（プロジェクト・リスト・タスク）
    let processor = repositories.automerge_sync().unwrap();
    assert!(
        processor
            .targets()
            .projects()
            .get_tasks(&project_id)
            .await?
            .is_empty()
    );
    assert_eq!(count(&repositories, SyncQueueStatus::Pending).await, 3);

    let report = processor.process_pending().await?;

    assert_eq!(report.processed, 3);
    assert_eq!(count(&repositories, SyncQueueStatus::Pending).await, 0);
    assert_eq!(count(&repositories, SyncQueueStatus::Processed).await, 3);
    let tasks = processor
        .targets()
        .projects()
        .get_tasks(&project_id)
        .await?;
    assert_eq!(
        tasks.iter().map(|task| task.id).collect::<Vec<_>>(),
        [f.task.id]
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_write_rolls_back_its_queue_entry() -> TestResult {
    let repositories = setup("a_failed_write_rolls_back").await?;
    let now = Utc::now();
    let missing = TagBookmark {
        id: TagBookmarkId::new(),
        user_id: UserId::new(),
        project_id: ProjectId::new(),
        tag_id: TagId::new(),
        order_index: 0,
        created_at: now,
        updated_at: now,
    };

    // キューの行を入れた後で SQLite の更新が失敗する
    let result = repositories.tag_bookmarks.update(&missing).await;

    assert!(matches!(result, Err(RepositoryError::NotFound(_))));
    assert_eq!(count(&repositories, SyncQueueStatus::Pending).await, 0);
    Ok(())
}

#[tokio::test]
async fn a_failing_change_holds_back_its_own_document_only() -> TestResult {
    let repositories = setup("a_failing_change_holds_back").await?;
    let stuck = ProjectId::new();
    let other = ProjectId::new();
    enqueue(
        &repositories,
        vec![
            delete_in_missing_project(stuck),
            task_save(stuck),
            task_save(other),
        ],
    )
    .await?;
    let processor = repositories.automerge_sync().unwrap();
    let repository = processor.queue().repository();

    let before = Utc::now();
    let report = processor.process_pending().await?;

    // 別ドキュメントの変更は進み、失敗したドキュメントの後続は追い越さない
    assert_eq!(report.processed, 1);
    assert_eq!(report.retried, 1);
    assert!(
        report
            .pending_documents
            .contains(&format!("project:{stuck}"))
    );
    let pending = repository.find_pending_after(0, 10).await?;
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].attempts, 1);
    // 検査までの経過時間に左右されないよう、パスを始める前の時刻と比べる
    assert!(
        pending[0]
            .next_attempt_at
            .is_some_and(|at| at >= before + backoff_after(1))
    );
    assert_eq!(pending[1].attempts, 0);

    // バックオフ中は再試行しない。
    // 初回の待ちは 1 秒しかなく、負荷が高いと次のパスまでに過ぎてしまうので、
    // 再試行の予定を十分先へずらしてから確かめる
    let far_future = Utc::now() + chrono::Duration::hours(1);
    repository
        .record_failure(pending[0].id, "held back by the test", far_future)
        .await?;
    let report = processor.process_pending().await?;
    assert_eq!((report.processed, report.retried), (0, 0));
    assert!(
        report
            .pending_documents
            .contains(&format!("project:{stuck}"))
    );

    // 読み取りバリアは、反映できていない変更があればエラーにする
    assert!(
        processor
            .flush_document(&format!("project:{stuck}"))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn an_undecodable_row_is_parked_as_failed_without_blocking_its_document() -> TestResult {
    let repositories = setup("an_undecodable_row_is_parked").await?;
    let project_id = ProjectId::new();
    let queue = repositories.automerge_sync().unwrap().queue();
    let txn = queue.begin(Vec::new()).await?;
    let broken = NewSyncQueueEntry {
        document_key: format!("project:{project_id}"),
        change_kind: "task.save".to_string(),
        payload: "{not json".to_string(),
    };
    let stored = queue
        .repository()
        .enqueue_with_txn(txn.txn(), &[broken], Utc::now())
        .await;
    txn.finish(stored).await?;
    enqueue(&repositories, vec![task_save(project_id)]).await?;

    let report = repositories
        .automerge_sync()
        .unwrap()
        .process_pending()
        .await?;

    assert_eq!((report.failed, report.processed), (1, 1));
    assert_eq!(count(&repositories, SyncQueueStatus::Failed).await, 1);
    Ok(())
}

#[tokio::test]
async fn processed_rows_are_deleted_after_thirty_days() -> TestResult {
    let repositories = setup("processed_rows_are_deleted").await?;
    let project_id = ProjectId::new();
    enqueue(
        &repositories,
        vec![
            task_save(project_id),
            task_save(project_id),
            task_save(project_id),
        ],
    )
    .await?;
    let processor = repositories.automerge_sync().unwrap();
    let ids: Vec<i64> = processor
        .queue()
        .repository()
        .find_pending_after(0, 10)
        .await?
        .iter()
        .map(|entry| entry.id)
        .collect();
    processor.process_pending().await?;
    // 失敗し続ける行（pending のまま残る）
    enqueue(
        &repositories,
        vec![delete_in_missing_project(ProjectId::new())],
    )
    .await?;

    let now = Utc::now();
    let repository = processor.queue().repository();
    repository
        .mark_processed(ids[0], now - chrono::Duration::days(31))
        .await?;
    repository
        .mark_processed(ids[1], now - chrono::Duration::days(29))
        .await?;

    let deleted = processor.cleanup_processed(now).await?;

    assert_eq!(deleted, 1);
    assert!(repository.find_by_id(ids[0]).await?.is_none());
    assert!(repository.find_by_id(ids[1]).await?.is_some());
    assert_eq!(count(&repositories, SyncQueueStatus::Processed).await, 2);
    assert_eq!(count(&repositories, SyncQueueStatus::Pending).await, 1);
    Ok(())
}

#[tokio::test]
async fn the_worker_drains_the_queue_in_the_background() -> TestResult {
    let repositories = setup("the_worker_drains_the_queue").await?;
    let worker = repositories
        .start_automerge_sync(&tokio::runtime::Handle::current())
        .expect("SQLite and Automerge are both enabled");
    let f = fixture();

    save_fixture(&repositories, &f).await?;

    let drained = tokio::time::timeout(Duration::from_secs(10), async {
        while count(&repositories, SyncQueueStatus::Pending).await > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        drained.is_ok(),
        "the worker should apply the queued changes"
    );
    assert_eq!(count(&repositories, SyncQueueStatus::Processed).await, 3);
    assert!(worker.shutdown(Duration::from_secs(5)).await);
    Ok(())
}

#[tokio::test]
async fn restoring_a_task_first_applies_the_queued_deletion() -> TestResult {
    let repositories = setup("restoring_a_task").await?;
    let f = fixture();
    let project_id = f.project.id;
    save_fixture(&repositories, &f).await?;
    repositories
        .delete_task_transactionally(&project_id, &f.task.id, &f.user_id, &f.timestamp)
        .await?;
    assert!(
        repositories
            .tasks
            .find_by_id(&project_id, &f.task.id)
            .await?
            .is_none()
    );

    // 削除はまだ Automerge に届いていないが、復元が先に反映してから読む
    repositories
        .restore_task_transactionally(&project_id, &f.task.id, &f.user_id, &Utc::now())
        .await?;

    let restored = repositories
        .tasks
        .find_by_id(&project_id, &f.task.id)
        .await?;
    assert!(restored.is_some_and(|task| !task.deleted));
    let processor = repositories.automerge_sync().unwrap();
    processor.process_pending().await?;
    let active = processor
        .targets()
        .projects()
        .get_active_tasks(&project_id)
        .await?;
    assert_eq!(
        active.iter().map(|task| task.id).collect::<Vec<_>>(),
        [f.task.id]
    );
    assert_eq!(count(&repositories, SyncQueueStatus::Pending).await, 0);
    Ok(())
}

/// 未処理の行の id を古い順に返す
async fn pending_ids(
    repositories: &InfrastructureRepositories,
) -> Result<Vec<i64>, Box<dyn Error>> {
    Ok(repositories
        .automerge_sync()
        .unwrap()
        .queue()
        .repository()
        .find_pending_after(0, 100)
        .await?
        .iter()
        .map(|entry| entry.id)
        .collect())
}

#[tokio::test]
async fn cleanup_keeps_the_newest_processed_row_of_each_document() -> TestResult {
    let repositories = setup("cleanup_keeps_the_newest").await?;
    let first = ProjectId::new();
    let second = ProjectId::new();
    enqueue(
        &repositories,
        vec![task_save(first), task_save(first), task_save(second)],
    )
    .await?;
    let ids = pending_ids(&repositories).await?;
    let processor = repositories.automerge_sync().unwrap();
    processor.process_pending().await?;
    let now = Utc::now();
    let repository = processor.queue().repository();
    for &id in &ids {
        repository
            .mark_processed(id, now - chrono::Duration::days(31))
            .await?;
    }

    let deleted = processor.cleanup_processed(now).await?;

    // 各ドキュメントの最新の行は、failed の行を戻してよいかの判断に使うため残す
    assert_eq!(deleted, 1);
    assert!(repository.find_by_id(ids[0]).await?.is_none());
    assert!(repository.find_by_id(ids[1]).await?.is_some());
    assert!(repository.find_by_id(ids[2]).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn a_failed_change_is_requeued_only_when_nothing_newer_was_applied() -> TestResult {
    let repositories = setup("a_failed_change_is_requeued").await?;
    let alone = ProjectId::new();
    let overtaken = ProjectId::new();
    enqueue(
        &repositories,
        vec![task_save(alone), task_save(overtaken), task_save(overtaken)],
    )
    .await?;
    let ids = pending_ids(&repositories).await?;
    let processor = repositories.automerge_sync().unwrap();
    let repository = processor.queue().repository();
    repository.mark_failed(ids[0], "disk full").await?;
    repository.mark_failed(ids[1], "disk full").await?;
    processor.process_pending().await?;

    assert_eq!(
        repositories.sync_queue_summary().await?,
        Some(SyncQueueSummary {
            pending: 0,
            failed: 2
        })
    );
    let failed = repositories.failed_sync_changes(10).await?;
    assert_eq!(
        failed.iter().map(|change| change.id).collect::<Vec<_>>(),
        [ids[0], ids[1]]
    );
    assert_eq!(failed[0].last_error.as_deref(), Some("disk full"));
    assert_eq!(failed[0].change_kind, "task.save");

    // 後の行が反映済みの行を戻すと、Automerge を古い内容へ巻き戻してしまう
    let report = repositories
        .requeue_failed_sync_changes(&[ids[0], ids[1], ids[2], 9_999])
        .await?;

    assert_eq!(
        report,
        SyncRequeueReport {
            requeued: vec![ids[0]],
            superseded: vec![ids[1]],
            not_failed: vec![ids[2], 9_999],
        }
    );
    let requeued = repository.find_by_id(ids[0]).await?.unwrap();
    assert_eq!(
        (requeued.status.as_str(), requeued.attempts),
        ("pending", 0)
    );
    assert_eq!(requeued.last_error.as_deref(), Some("disk full"));
    let report = processor.process_pending().await?;
    assert_eq!(report.processed, 1);
    assert_eq!(
        repositories.sync_queue_summary().await?,
        Some(SyncQueueSummary {
            pending: 0,
            failed: 1
        })
    );
    Ok(())
}

#[tokio::test]
async fn a_superseded_change_stays_failed_after_cleanup() -> TestResult {
    let repositories = setup("a_superseded_change_stays_failed").await?;
    let project_id = ProjectId::new();
    enqueue(
        &repositories,
        vec![task_save(project_id), task_save(project_id)],
    )
    .await?;
    let ids = pending_ids(&repositories).await?;
    let processor = repositories.automerge_sync().unwrap();
    let repository = processor.queue().repository();
    repository.mark_failed(ids[0], "disk full").await?;
    processor.process_pending().await?;
    let now = Utc::now();
    repository
        .mark_processed(ids[1], now - chrono::Duration::days(31))
        .await?;

    processor.cleanup_processed(now).await?;
    let report = repositories.requeue_failed_sync_changes(&[ids[0]]).await?;

    assert_eq!(report.superseded, [ids[0]]);
    Ok(())
}

async fn project_document(
    repositories: &InfrastructureRepositories,
    project_id: &ProjectId,
) -> Result<Document, Box<dyn Error>> {
    Ok(repositories
        .automerge_sync()
        .unwrap()
        .targets()
        .document(&DocumentType::Project(*project_id))
        .await?)
}

/// 未処理の行のうち `skipped` 番目だけを諦め、残りを反映する
async fn give_up_on(repositories: &InfrastructureRepositories, skipped: usize) -> TestResult {
    let ids = pending_ids(repositories).await?;
    let processor = repositories.automerge_sync().unwrap();
    processor
        .queue()
        .repository()
        .mark_failed(ids[skipped], "disk full")
        .await?;
    processor.process_pending().await?;
    Ok(())
}

#[tokio::test]
async fn a_superseded_change_is_repaired_from_the_saved_data() -> TestResult {
    let repositories = setup("a_superseded_change_is_repaired").await?;
    let f = fixture();
    let project_id = f.project.id;
    save_fixture(&repositories, &f).await?;
    let processor = repositories.automerge_sync().unwrap();
    processor.process_pending().await?;

    let list = TaskList {
        name: "改名".to_string(),
        ..f.task_list.clone()
    };
    let now = Utc::now();
    repositories
        .task_lists
        .save(&project_id, &list, &f.user_id, &now)
        .await?;
    let mut task = f.task.clone();
    task.title = "後の変更".to_string();
    repositories
        .tasks
        .save(&project_id, &task, &f.user_id, &now)
        .await?;
    give_up_on(&repositories, 0).await?;
    let lists = processor
        .targets()
        .projects()
        .get_task_lists(&project_id)
        .await?;
    assert_eq!(lists[0].name, "リスト", "the rename never arrived");

    let report = repositories.repair_failed_sync_changes().await?;

    assert_eq!(report.repaired, [format!("project:{project_id}")]);
    assert!(report.not_repaired.is_empty());
    let lists = processor
        .targets()
        .projects()
        .get_task_lists(&project_id)
        .await?;
    assert_eq!(lists[0].name, "改名");
    assert_eq!(lists[0].updated_by, f.user_id);
    assert_eq!(count(&repositories, SyncQueueStatus::Failed).await, 0);
    assert_eq!(
        repositories.repair_failed_sync_changes().await?,
        SyncRepairReport::default(),
        "nothing is left to repair"
    );
    Ok(())
}

/// 消したことが届いていなければ、Automerge でもゴミ箱に入れる。無かったことにして生き返らせない
#[tokio::test]
async fn a_failed_deletion_is_repaired_as_a_deletion() -> TestResult {
    let repositories = setup("a_failed_deletion_is_repaired").await?;
    let f = fixture();
    let project_id = f.project.id;
    save_fixture(&repositories, &f).await?;
    let processor = repositories.automerge_sync().unwrap();
    processor.process_pending().await?;
    repositories
        .delete_task_transactionally(&project_id, &f.task.id, &f.user_id, &Utc::now())
        .await?;
    give_up_on(&repositories, 0).await?;

    repositories.repair_failed_sync_changes().await?;

    let tasks = processor
        .targets()
        .projects()
        .get_tasks(&project_id)
        .await?;
    assert!(tasks[0].deleted);
    assert_eq!(count(&repositories, SyncQueueStatus::Failed).await, 0);
    Ok(())
}

/// ふだんの反映と同じ内容なら、違いは無いはず。余計な変更を書くと、ほかの人の記録を書き直してしまう
#[tokio::test]
async fn repairing_a_document_that_is_already_right_writes_nothing() -> TestResult {
    let repositories = setup("repairing_a_right_document").await?;
    let mut f = fixture();
    let project_id = f.project.id;
    f.task.reminders = vec![f.timestamp - chrono::Duration::hours(1), f.timestamp];
    f.task.is_archived = true;
    f.task_list.is_archived = true;
    f.task.plan_start_date = Some(f.timestamp);
    save_fixture(&repositories, &f).await?;
    let (user, now) = (&f.user_id, &f.timestamp);
    let assignee = User {
        id: *user,
        handle_id: "assignee".to_string(),
        display_name: "担当".to_string(),
        email: None,
        avatar_url: None,
        bio: None,
        timezone: None,
        is_active: true,
        created_at: *now,
        updated_at: *now,
        deleted: false,
        updated_by: *user,
        signing_root: None,
        signing_keys: Vec::new(),
    };
    repositories.users.save(&assignee, user, now).await?;
    let child = child_of(&f.task, "子");
    repositories
        .tasks
        .save(&project_id, &child, user, now)
        .await?;
    let tag = Tag {
        id: TagId::new(),
        name: "タグ".to_string(),
        color: Some("#ff0000".to_string()),
        order_index: Some(1),
        created_at: *now,
        updated_at: *now,
        deleted: false,
        updated_by: *user,
    };
    repositories.tags.save(&project_id, &tag, user, now).await?;
    repositories
        .task_tags
        .add(&project_id, &f.task.id, &tag.id, user, now)
        .await?;
    let rule = RecurrenceRule {
        id: RecurrenceRuleId::new(),
        unit: RecurrenceUnit::Week,
        interval: 2,
        days_of_week: Some(vec![DayOfWeek::Monday]),
        details: None,
        adjustment: None,
        end_date: Some(*now),
        max_occurrences: Some(3),
        created_at: *now,
        updated_at: *now,
        deleted: false,
        updated_by: *user,
    };
    repositories
        .recurrence_rules
        .save(&project_id, &rule, user, now)
        .await?;
    repositories
        .task_recurrences
        .add(&project_id, &f.task.id, &rule.id, user, now)
        .await?;
    repositories
        .task_assignments
        .add(&project_id, &child.id, user, user, now)
        .await?;
    let ids = pending_ids(&repositories).await?;
    let processor = repositories.automerge_sync().unwrap();
    let report = processor.process_pending().await?;
    assert_eq!((report.failed, report.retried), (0, 0));
    for id in ids {
        processor
            .queue()
            .repository()
            .mark_failed(id, "applied after all")
            .await?;
    }
    let document = project_document(&repositories, &project_id).await?;
    let before = document.heads();

    let report = repositories.repair_failed_sync_changes().await?;

    assert!(report.not_repaired.is_empty(), "{report:?}");
    assert_eq!(document.heads(), before);
    assert_eq!(count(&repositories, SyncQueueStatus::Failed).await, 0);
    Ok(())
}

/// 作成そのものが届いていない文書は、中身の無いところから作る
#[tokio::test]
async fn a_document_that_never_arrived_is_repaired() -> TestResult {
    let repositories = setup("a_document_that_never_arrived").await?;
    let f = fixture();
    let project_id = f.project.id;
    save_fixture(&repositories, &f).await?;
    let processor = repositories.automerge_sync().unwrap();
    for id in pending_ids(&repositories).await? {
        processor
            .queue()
            .repository()
            .mark_failed(id, "disk full")
            .await?;
    }

    let report = repositories.repair_failed_sync_changes().await?;

    assert_eq!(report.repaired, [format!("project:{project_id}")]);
    let projects = processor.targets().projects();
    let project = projects
        .get_project(&project_id.to_string())
        .await?
        .expect("the project arrived");
    assert_eq!(project.owner_id, Some(f.user_id));
    assert_eq!(
        projects.get_tasks(&project_id).await?[0].title,
        f.task.title
    );
    Ok(())
}

#[tokio::test]
async fn stopping_the_automerge_repo_leaves_the_applied_changes_on_disk() -> TestResult {
    let dir = TestPathGenerator::generate_test_dir(file!(), "stopping_the_automerge_repo");
    std::fs::create_dir_all(&dir)?;
    let f = fixture();
    let project_id = f.project.id;
    {
        let repositories = setup_in(&dir).await?;
        save_fixture(&repositories, &f).await?;
        repositories
            .automerge_sync()
            .unwrap()
            .process_pending()
            .await?;

        assert!(repositories.stop_automerge_repo(Duration::from_secs(10)));
    }

    let reopened = setup_in(&dir).await?;
    let tasks = reopened
        .automerge_sync()
        .unwrap()
        .targets()
        .projects()
        .get_tasks(&project_id)
        .await?;
    assert_eq!(
        tasks.iter().map(|task| task.id).collect::<Vec<_>>(),
        [f.task.id]
    );
    Ok(())
}

/// `parent` の子タスク（リストには属さない）
fn child_of(parent: &Task, title: &str) -> Task {
    Task {
        id: TaskId::new(),
        list_id: None,
        parent_task_id: Some(parent.id),
        title: title.to_string(),
        ..parent.clone()
    }
}

#[tokio::test]
async fn deleting_a_task_takes_its_subtree_and_restoring_brings_it_back() -> TestResult {
    let repositories = setup("deleting_a_task_takes_its_subtree").await?;
    let f = fixture();
    let project_id = f.project.id;
    save_fixture(&repositories, &f).await?;
    let child = child_of(&f.task, "子");
    let grandchild = child_of(&child, "孫");
    for task in [&child, &grandchild] {
        repositories
            .tasks
            .save(&project_id, task, &f.user_id, &f.timestamp)
            .await?;
    }

    repositories
        .delete_task_transactionally(&project_id, &f.task.id, &f.user_id, &Utc::now())
        .await?;
    for id in [f.task.id, child.id, grandchild.id] {
        assert!(
            repositories
                .tasks
                .find_by_id(&project_id, &id)
                .await?
                .is_none()
        );
    }

    repositories
        .restore_task_transactionally(&project_id, &f.task.id, &f.user_id, &Utc::now())
        .await?;

    let restored_child = repositories
        .tasks
        .find_by_id(&project_id, &child.id)
        .await?
        .expect("child is back");
    assert_eq!(restored_child.parent_task_id, Some(f.task.id));
    let restored_grandchild = repositories
        .tasks
        .find_by_id(&project_id, &grandchild.id)
        .await?
        .expect("grandchild is back");
    assert_eq!(restored_grandchild.parent_task_id, Some(child.id));
    let processor = repositories.automerge_sync().unwrap();
    processor.process_pending().await?;
    let mut active: Vec<TaskId> = processor
        .targets()
        .projects()
        .get_active_tasks(&project_id)
        .await?
        .iter()
        .map(|task| task.id)
        .collect();
    active.sort();
    let mut expected = vec![f.task.id, child.id, grandchild.id];
    expected.sort();
    assert_eq!(active, expected);
    Ok(())
}

/// アプリの更新前にキューへ入ったサブタスクの行は、親を持つタスクとして Automerge に入る
#[tokio::test]
async fn a_queued_legacy_subtask_lands_as_a_child_task() -> TestResult {
    let repositories = setup("a_queued_legacy_subtask").await?;
    let f = fixture();
    let project_id = f.project.id;
    save_fixture(&repositories, &f).await?;
    let subtask_id = TaskId::new();
    let legacy: AutomergeChange = serde_json::from_value(serde_json::json!({
        "target": "sub_task",
        "change": {
            "op": "save",
            "project_id": project_id,
            "entity": {
                "id": subtask_id,
                "task_id": f.task.id,
                "title": "旧サブタスク",
                "status": "not_started",
                "priority": null,
                "order_index": 0,
                "completed": true,
                "created_at": f.timestamp,
                "updated_at": f.timestamp,
                "deleted": false,
                "updated_by": f.user_id,
            },
            "user_id": f.user_id,
            "timestamp": f.timestamp,
        }
    }))?;
    enqueue(&repositories, vec![legacy]).await?;

    let processor = repositories.automerge_sync().unwrap();
    let report = processor.process_pending().await?;

    assert_eq!(report.processed, 4);
    let tasks = processor
        .targets()
        .projects()
        .get_tasks(&project_id)
        .await?;
    let child = tasks
        .iter()
        .find(|task| task.id == subtask_id)
        .expect("legacy subtask was applied");
    assert_eq!(child.parent_task_id, Some(f.task.id));
    assert_eq!(child.status, TaskStatus::Completed);
    Ok(())
}

/// 完了にした時刻は状態と一緒に記録され、取り消すと消える。系列と習慣の設定は変わらない
#[tokio::test]
async fn completing_a_task_records_when_and_reopening_clears_it() -> TestResult {
    let repositories = setup("completing_a_task_records_when_and_reopening_clears_it").await?;
    let mut f = fixture();
    let series = TaskId::new();
    f.task.series_id = Some(series);
    f.task.is_habit = true;
    save_fixture(&repositories, &f).await?;

    let set_status = async |status: TaskStatus| {
        let patch = PartialTask {
            status: Some(status),
            ..Default::default()
        };
        let project_id = f.project.id;
        task_facades::update_task(&repositories, &project_id, &f.task.id, &patch, &f.user_id)
            .await?;
        let task = task_facades::get_task(&repositories, &project_id, &f.task.id).await?;
        Ok::<Task, Box<dyn Error>>(task.expect("the task is stored"))
    };

    let before = Utc::now();
    let done = set_status(TaskStatus::Completed).await?;
    let finished = done.do_end_date.expect("the finish time is recorded");
    assert!(finished >= before && finished <= Utc::now());
    assert_eq!(done.series(), series);
    assert!(done.is_habit);

    // 完了のまま保存し直しても、記録は動かない
    let again = set_status(TaskStatus::Completed).await?;
    assert_eq!(again.do_end_date, Some(finished));

    let reopened = set_status(TaskStatus::NotStarted).await?;
    assert_eq!(reopened.do_end_date, None);
    assert!(reopened.is_habit);
    Ok(())
}

fn weekly(user_id: UserId, max_occurrences: i32) -> RecurrenceRule {
    let now = Utc::now();
    RecurrenceRule {
        id: RecurrenceRuleId::new(),
        unit: RecurrenceUnit::Week,
        interval: 1,
        days_of_week: None,
        details: None,
        adjustment: None,
        end_date: None,
        max_occurrences: Some(max_occurrences),
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: user_id,
    }
}

fn status_patch(status: TaskStatus) -> PartialTask {
    PartialTask {
        status: Some(status),
        ..Default::default()
    }
}

/// タスクに付いているルールの残りの回数
async fn occurrences_left(
    repositories: &InfrastructureRepositories,
    project_id: &ProjectId,
    task_id: &TaskId,
) -> Result<Option<i32>, Box<dyn Error>> {
    let links = repositories
        .task_recurrences
        .find_relations(project_id, task_id)
        .await?;
    let Some(link) = links.first() else {
        return Ok(None);
    };
    let rule = repositories
        .recurrence_rules
        .find_by_id(project_id, &link.recurrence_rule_id)
        .await?;
    Ok(rule.and_then(|rule| rule.max_occurrences))
}

/// 完了と次の回の作成は 1 つの操作で、取り消しも 1 つの操作で元へ戻る
#[tokio::test]
async fn a_series_moves_on_and_back_as_one_operation() -> TestResult {
    let repositories = setup("a_series_moves_on_and_back").await?;
    let f = fixture();
    let (project_id, user) = (f.project.id, f.user_id);
    save_fixture(&repositories, &f).await?;
    let rule = weekly(user, 3);
    recurrence_facades::set_recurrence(
        &repositories,
        &project_id,
        &f.task.id,
        rule.clone(),
        true,
        &user,
    )
    .await?;
    let tag =
        task_facades::add_task_tag(&repositories, &project_id, &f.task.id, "家事", &user).await?;

    let next = Task {
        id: TaskId::new(),
        tag_ids: vec![tag.id, TagId::new()],
        ..f.task.clone()
    };
    let next_child = child_of(&next, "子");
    let handed_over = RecurrenceRule {
        max_occurrences: Some(2),
        ..rule.clone()
    };
    recurrence_facades::complete_and_hand_over(
        &repositories,
        &project_id,
        &f.task.id,
        &status_patch(TaskStatus::Completed),
        &[next.clone(), next_child.clone()],
        handed_over,
        &user,
    )
    .await?;

    let find = async |id: TaskId| repositories.tasks.find_by_id(&project_id, &id).await;
    let done = find(f.task.id).await?.unwrap();
    assert_eq!(done.status, TaskStatus::Completed);
    assert!(done.do_end_date.is_some());
    // もう無いタグは飛ばす
    assert_eq!(find(next.id).await?.unwrap().tag_ids, [tag.id]);
    let child = find(next_child.id).await?.unwrap();
    assert_eq!(child.parent_task_id, Some(next.id));
    let left = async |id: TaskId| occurrences_left(&repositories, &project_id, &id).await;
    assert_eq!(left(f.task.id).await?, None);
    assert_eq!(left(next.id).await?, Some(2));

    recurrence_facades::reopen_and_withdraw(
        &repositories,
        &project_id,
        &f.task.id,
        &status_patch(TaskStatus::NotStarted),
        &next.id,
        rule,
        &user,
    )
    .await?;

    let reopened = find(f.task.id).await?.unwrap();
    assert_eq!(reopened.status, TaskStatus::NotStarted);
    assert_eq!(reopened.do_end_date, None);
    assert_eq!(left(f.task.id).await?, Some(3));
    assert!(find(next.id).await?.is_none());
    assert!(find(next_child.id).await?.is_none());

    // Automerge にも同じ内容が届く
    let processor = repositories.automerge_sync().unwrap();
    let report = processor.process_pending().await?;
    assert_eq!((report.failed, report.retried), (0, 0));
    let active = processor
        .targets()
        .projects()
        .get_active_tasks(&project_id)
        .await?;
    let active: Vec<TaskId> = active.iter().map(|task| task.id).collect();
    assert_eq!(active, [f.task.id]);
    Ok(())
}

/// 途中の書き込みが失敗したら、それより前の書き込みも、Automerge への変更も残らない
#[tokio::test]
async fn a_series_that_fails_to_move_on_leaves_everything_as_it_was() -> TestResult {
    let repositories = setup("a_series_that_fails_to_move_on").await?;
    let f = fixture();
    let (project_id, user) = (f.project.id, f.user_id);
    save_fixture(&repositories, &f).await?;
    let rule = weekly(user, 3);
    recurrence_facades::set_recurrence(
        &repositories,
        &project_id,
        &f.task.id,
        rule.clone(),
        true,
        &user,
    )
    .await?;
    let queued = count(&repositories, SyncQueueStatus::Pending).await;

    let next = Task {
        id: TaskId::new(),
        ..f.task.clone()
    };
    // 居ない人は担当者にできない。完了と次の回の保存の後で失敗する
    let bad_child = Task {
        assigned_user_ids: vec![UserId::new()],
        ..child_of(&next, "子")
    };
    let result = recurrence_facades::complete_and_hand_over(
        &repositories,
        &project_id,
        &f.task.id,
        &status_patch(TaskStatus::Completed),
        &[next.clone(), bad_child],
        rule,
        &user,
    )
    .await;

    assert!(result.is_err());
    let tasks = repositories.tasks.find_all(&project_id).await?;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].status, TaskStatus::NotStarted);
    let left = occurrences_left(&repositories, &project_id, &f.task.id).await?;
    assert_eq!(left, Some(3));
    assert_eq!(count(&repositories, SyncQueueStatus::Pending).await, queued);
    Ok(())
}

/// 次の回の削除まで済んだ後で失敗しても、次の回とその繰り返しは残る
#[tokio::test]
async fn a_failed_withdrawal_brings_the_deleted_task_back() -> TestResult {
    let repositories = setup("a_failed_withdrawal").await?;
    let f = fixture();
    let (project_id, user, now) = (f.project.id, f.user_id, Utc::now());
    save_fixture(&repositories, &f).await?;
    let child = child_of(&f.task, "子");
    task_facades::create_tasks(
        &repositories,
        &project_id,
        std::slice::from_ref(&child),
        &user,
    )
    .await?;
    let rule = weekly(user, 3);
    recurrence_facades::set_recurrence(&repositories, &project_id, &f.task.id, rule, true, &user)
        .await?;

    let result = repositories
        .write_transactionally(
            &project_id,
            vec![
                ProjectWrite::ClearTaskRecurrence(f.task.id),
                ProjectWrite::DeleteTask(f.task.id),
                // 無いタスクには付けられない
                ProjectWrite::SetTaskRecurrence {
                    task_id: TaskId::new(),
                    rule_id: RecurrenceRuleId::new(),
                },
            ],
            &user,
            &now,
        )
        .await;

    assert!(result.is_err());
    assert_eq!(repositories.tasks.find_all(&project_id).await?.len(), 2);
    let left = occurrences_left(&repositories, &project_id, &f.task.id).await?;
    assert_eq!(left, Some(3));
    Ok(())
}

/// 並び替えは、1 つでも保存できなければどのタスクも動かない
#[tokio::test]
async fn a_batch_of_updates_is_saved_together_or_not_at_all() -> TestResult {
    let repositories = setup("a_batch_of_updates").await?;
    let f = fixture();
    let (project_id, user) = (f.project.id, f.user_id);
    save_fixture(&repositories, &f).await?;
    let other = Task {
        id: TaskId::new(),
        order_index: 1,
        ..f.task.clone()
    };
    task_facades::create_tasks(
        &repositories,
        &project_id,
        std::slice::from_ref(&other),
        &user,
    )
    .await?;
    let moved = |order_index: i32, list_id: Option<TaskListId>| PartialTask {
        order_index: Some(order_index),
        list_id: list_id.map(Some),
        ..Default::default()
    };
    let order = async || -> Result<Vec<i32>, Box<dyn Error>> {
        let mut order = Vec::new();
        for id in [f.task.id, other.id] {
            let task = repositories.tasks.find_by_id(&project_id, &id).await?;
            order.push(task.unwrap().order_index);
        }
        Ok(order)
    };

    let missing_list = Some(TaskListId::new());
    let updates = [
        (f.task.id, moved(5, None)),
        (other.id, moved(6, missing_list)),
    ];
    let result = task_facades::update_tasks(&repositories, &project_id, &updates, &user).await;
    assert!(result.is_err());
    assert_eq!(order().await?, [0, 1]);

    let updates = [(f.task.id, moved(5, None)), (other.id, moved(6, None))];
    task_facades::update_tasks(&repositories, &project_id, &updates, &user).await?;
    assert_eq!(order().await?, [5, 6]);
    Ok(())
}

/// 付ける相手のタスクが無ければ、新しいタグも作らない
#[tokio::test]
async fn a_new_tag_is_not_left_behind_when_it_cannot_be_attached() -> TestResult {
    let repositories = setup("a_new_tag_is_not_left_behind").await?;
    let f = fixture();
    let project_id = f.project.id;
    save_fixture(&repositories, &f).await?;

    let result = task_facades::add_task_tag(
        &repositories,
        &project_id,
        &TaskId::new(),
        "家事",
        &f.user_id,
    )
    .await;

    assert!(result.is_err());
    assert!(repositories.tags.find_all(&project_id).await?.is_empty());
    Ok(())
}

/// 繰り返しを外すと、ルールも残らない
#[tokio::test]
async fn clearing_a_schedule_removes_its_rule() -> TestResult {
    let repositories = setup("clearing_a_schedule").await?;
    let f = fixture();
    let (project_id, user, task) = (f.project.id, f.user_id, f.task.id);
    save_fixture(&repositories, &f).await?;
    let rule = weekly(user, 3);
    let rule_id = Some(rule.id);
    recurrence_facades::set_recurrence(&repositories, &project_id, &task, rule, true, &user)
        .await?;

    recurrence_facades::clear_recurrence(&repositories, &project_id, &task, rule_id, &user).await?;

    let left = occurrences_left(&repositories, &project_id, &task).await?;
    assert_eq!(left, None);
    let rules = repositories.recurrence_rules.find_all(&project_id).await?;
    assert!(rules.is_empty());
    Ok(())
}
