//! 同期フォルダによる同期の統合テスト: 2 台の端末が 1 つのフォルダで同期する
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use flequit_core::facades::{account_facades, initialization_facades, project_sharing_facades};
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure::folder_sync::LocalCopies;
use flequit_infrastructure::{InfrastructureRepositories, UnifiedConfig};
use flequit_model::models::task_projects::project::Project;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_platform::{FolderEntry, FolderStore, PlatformError, PlatformResult};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_testing::TestPathGenerator;

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct MemoryStore(Mutex<HashMap<String, Vec<u8>>>);

impl SecretStore for MemoryStore {
    fn read_secret(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.lock().unwrap().get(name).cloned())
    }
    fn write_secret(&self, name: &str, secret: &[u8]) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .insert(name.to_string(), secret.to_vec());
        Ok(())
    }
    fn delete_secret(&self, name: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(name);
        Ok(())
    }
}

struct Device {
    repositories: InfrastructureRepositories,
    store: MemoryStore,
}

async fn device(dir: &Path) -> Result<Device, Box<dyn Error>> {
    std::fs::create_dir_all(dir)?;
    let automerge_dir = TestPathGenerator::create_automerge_dir(dir)?;
    let config = UnifiedConfig::new(true, true, true)
        .with_storage_paths(dir.join("flequit.sqlite"), automerge_dir);
    let repositories = InfrastructureRepositories::setup_with_sqlite_and_automerge(config).await?;
    initialization_facades::load_current_account(&repositories).await?;
    Ok(Device {
        repositories,
        store: MemoryStore::default(),
    })
}

impl Device {
    async fn sync(
        &self,
    ) -> Result<flequit_core::ports::folder_sync::FolderSyncReport, Box<dyn Error>> {
        Ok(account_facades::sync_folder_now(&self.repositories, &HashSet::new(), true).await?)
    }

    async fn primary_user(&self) -> Result<UserId, Box<dyn Error>> {
        Ok(
            initialization_facades::load_current_account(&self.repositories)
                .await?
                .expect("an account")
                .primary_user()
                .expect("a user")
                .user_id,
        )
    }

    async fn project_owned_by(&self, user: UserId) -> Result<Option<Project>, Box<dyn Error>> {
        Ok(self
            .repositories
            .projects
            .find_all()
            .await?
            .into_iter()
            .find(|project| project.owner_id == Some(user)))
    }

    async fn rename(&self, project: &Project, name: &str) -> TestResult {
        let user = self.primary_user().await?;
        let mut renamed = project.clone();
        renamed.name = name.to_string();
        renamed.updated_by = user;
        renamed.updated_at = Utc::now();
        self.repositories
            .projects
            .save(&renamed, &user, &Utc::now())
            .await?;
        Ok(())
    }

    async fn project_name(&self, id: &ProjectId) -> Result<Option<String>, Box<dyn Error>> {
        Ok(self
            .repositories
            .projects
            .find_by_id(id)
            .await?
            .map(|project| project.name))
    }
}

fn dirs(case: &str) -> Result<(PathBuf, PathBuf, PathBuf), Box<dyn Error>> {
    let base = TestPathGenerator::generate_test_dir(file!(), case);
    let folder = base.join("shared");
    std::fs::create_dir_all(&folder)?;
    Ok((base.join("a"), base.join("b"), folder))
}

/// A が鍵を作って同期フォルダを決め、B が参加して A が承認するまで
async fn paired(case: &str) -> Result<(Device, Device, PathBuf, UserId), Box<dyn Error>> {
    let (a_dir, b_dir, folder) = dirs(case)?;
    let a = device(&a_dir).await?;
    let b = device(&b_dir).await?;
    account_facades::set_up_signing(&a.repositories, &a.store).await?;
    account_facades::set_sync_folder(&a.repositories, Some(folder.clone())).await?;
    let user = a.primary_user().await?;
    a.sync().await?;

    let candidates = account_facades::folder_users(&b.repositories, &folder).await?;
    assert_eq!(
        candidates.iter().map(|c| c.user_id).collect::<Vec<_>>(),
        [user]
    );
    let code_on_b =
        account_facades::join_folder_user(&b.repositories, &b.store, folder.clone(), &user, "B")
            .await?;
    let status = account_facades::folder_sync_status(&b.repositories).await?;
    assert!(
        status.awaiting_approval,
        "B waits for approval after joining"
    );
    assert_eq!(
        status.confirmation_code.as_deref(),
        Some(code_on_b.as_str())
    );

    a.sync().await?;
    let pending = account_facades::pending_devices(&a.repositories).await?;
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].confirmation_code, code_on_b,
        "both screens show the same code"
    );
    account_facades::approve_device(&a.repositories, &pending[0].device_id).await?;
    assert!(
        account_facades::pending_devices(&a.repositories)
            .await?
            .is_empty()
    );
    a.sync().await?;
    b.sync().await?;
    assert!(
        !account_facades::folder_sync_status(&b.repositories)
            .await?
            .awaiting_approval,
        "B's key is approved once A's profile arrives"
    );
    Ok((a, b, folder, user))
}

#[tokio::test]
async fn two_devices_sync_a_project_both_ways_after_approval() -> TestResult {
    let (a, b, _folder, user) = paired("both_ways").await?;

    let project = a.project_owned_by(user).await?.expect("A's project");
    assert_eq!(
        b.project_name(&project.id).await?.as_deref(),
        Some(project.name.as_str()),
        "B receives A's project"
    );
    assert_eq!(
        b.primary_user().await?,
        user,
        "B now works as the shared user"
    );

    a.rename(&project, "From A").await?;
    a.sync().await?;
    b.sync().await?;
    assert_eq!(
        b.project_name(&project.id).await?.as_deref(),
        Some("From A")
    );

    let on_b = b
        .repositories
        .projects
        .find_by_id(&project.id)
        .await?
        .expect("project on B");
    b.rename(&on_b, "From B").await?;
    let report = b.sync().await?;
    assert!(report.sent_documents > 0);
    let report = a.sync().await?;
    assert_eq!(
        a.project_name(&project.id).await?.as_deref(),
        Some("From B")
    );
    assert_eq!(
        report.quarantined_changes, 0,
        "B's signed change is accepted"
    );
    Ok(())
}

#[tokio::test]
async fn projects_from_before_joining_are_still_written_as_their_own_user() -> TestResult {
    let (a, b, _folder, joined) = paired("own_users").await?;
    let own = account_facades::load_own_users(&b.repositories)
        .await?
        .expect("registered users");
    assert_eq!(own.default_user(), joined);
    let [_, before] = own.registered() else {
        panic!("B keeps the user it had before joining");
    };

    let old = b.project_owned_by(*before).await?.expect("B's own project");
    let shared = a.project_owned_by(joined).await?.expect("A's project");
    assert_eq!(own.in_project(&old.id), *before);
    assert_eq!(own.in_project(&shared.id), joined);
    Ok(())
}

#[tokio::test]
async fn a_device_that_is_not_approved_has_its_changes_held_back() -> TestResult {
    let (a_dir, b_dir, folder) = dirs("unapproved")?;
    let a = device(&a_dir).await?;
    let b = device(&b_dir).await?;
    account_facades::set_up_signing(&a.repositories, &a.store).await?;
    account_facades::set_sync_folder(&a.repositories, Some(folder.clone())).await?;
    let user = a.primary_user().await?;
    a.sync().await?;
    account_facades::join_folder_user(&b.repositories, &b.store, folder.clone(), &user, "B")
        .await?;
    // A はまだ承認していない。B は A のプロジェクトを受け取れない（A の変更は受け取れる）
    b.sync().await?;
    let project = a.project_owned_by(user).await?.expect("A's project");
    let on_b = b
        .repositories
        .projects
        .find_by_id(&project.id)
        .await?
        .expect("B received A's project");
    b.rename(&on_b, "Sneaky").await?;
    b.sync().await?;

    let report = a.sync().await?;
    assert_ne!(
        a.project_name(&project.id).await?.as_deref(),
        Some("Sneaky")
    );
    assert!(
        report.quarantined_changes > 0,
        "the unapproved change is held back"
    );
    assert!(!account_facades::quarantined_changes(&a.repositories)?.is_empty());

    // 承認すると、隔離していた変更を確かめ直して取り込む
    let pending = account_facades::pending_devices(&a.repositories).await?;
    account_facades::approve_device(&a.repositories, &pending[0].device_id).await?;
    let report = a.sync().await?;
    assert_eq!(
        a.project_name(&project.id).await?.as_deref(),
        Some("Sneaky")
    );
    assert_eq!(report.quarantined_changes, 0);
    assert!(account_facades::quarantined_changes(&a.repositories)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_lost_device_can_be_replaced_with_the_recovery_key_and_revoked() -> TestResult {
    let (a_dir, b_dir, folder) = dirs("recovery")?;
    let a = device(&a_dir).await?;
    let setup = account_facades::set_up_signing(&a.repositories, &a.store).await?;
    account_facades::set_sync_folder(&a.repositories, Some(folder.clone())).await?;
    let user = a.primary_user().await?;
    a.sync().await?;

    // A を失くした: B は復旧鍵で自分を承認する
    let b = device(&b_dir).await?;
    account_facades::join_folder_user(&b.repositories, &b.store, folder.clone(), &user, "B")
        .await?;
    assert!(
        account_facades::approve_with_recovery(&b.repositories, "AAAA-BBBB")
            .await
            .is_err()
    );
    account_facades::approve_with_recovery(&b.repositories, &setup.recovery_code).await?;
    assert!(
        !account_facades::folder_sync_status(&b.repositories)
            .await?
            .awaiting_approval
    );

    // B から A の鍵を失効させる
    let keys = account_facades::device_keys(&b.repositories).await?;
    let lost = keys
        .iter()
        .find(|key| key.role == "device" && !key.this_device)
        .expect("A's key");
    account_facades::revoke_device(&b.repositories, &lost.key_id).await?;
    let keys = account_facades::device_keys(&b.repositories).await?;
    assert!(
        keys.iter()
            .any(|key| key.key_id == lost.key_id && key.revoked)
    );
    let mine = keys.iter().find(|key| key.this_device).expect("B's key");
    assert!(
        account_facades::revoke_device(&b.repositories, &mine.key_id)
            .await
            .is_err()
    );
    Ok(())
}

/// 作り直しが済んでいない印が残っていれば、新しい変更が届かなくても SQLite を作り直す
#[tokio::test]
async fn an_unfinished_rebuild_is_done_by_the_next_sync() -> TestResult {
    let base = TestPathGenerator::generate_test_dir(file!(), "unfinished_rebuild");
    let folder = base.join("shared");
    std::fs::create_dir_all(&folder)?;
    let a = device(&base.join("a")).await?;
    let b = device(&base.join("b")).await?;
    account_facades::set_up_signing(&a.repositories, &a.store).await?;
    account_facades::set_sync_folder(&a.repositories, Some(folder.clone())).await?;
    let user = a.primary_user().await?;
    a.sync().await?;
    account_facades::join_folder_user(&b.repositories, &b.store, folder, &user, "B").await?;
    b.sync().await?;
    let project = a.project_owned_by(user).await?.expect("A's project");
    assert!(b.project_name(&project.id).await?.is_some());

    // 作り直しの前に止まったように、SQLite だけを古い内容にする
    let mut stale = project.clone();
    stale.name = "Stale".to_string();
    b.repositories
        .sqlite_repositories()
        .expect("SQLite")
        .read()
        .await
        .projects()
        .save(&stale, &user, &Utc::now())
        .await?;
    b.sync().await?;
    assert_eq!(b.project_name(&project.id).await?.as_deref(), Some("Stale"));

    let marks = b
        .repositories
        .config()
        .automerge_path
        .clone()
        .expect("an Automerge directory")
        .join("rebuild");
    std::fs::create_dir_all(&marks)?;
    let mark = marks.join(format!("project_{}.automerge", project.id));
    std::fs::write(&mark, [])?;
    let report = b.sync().await?;
    assert_eq!(report.rebuilt_projects, [project.id]);
    assert_eq!(
        b.project_name(&project.id).await?.as_deref(),
        Some(project.name.as_str())
    );
    assert!(!mark.exists(), "the mark goes once the rebuild is done");
    Ok(())
}

/// 反映を諦めた手元の変更と、ほかの端末の変更が重なっても、どちらも消えない
///
/// B は、待っている変更があるうちに A の変更を取り込む。その変更を諦めると、SQLite には A の変更が無く、
/// Automerge には B の変更が無い状態になる。
#[tokio::test]
async fn a_failed_change_survives_a_change_from_another_device() -> TestResult {
    let (a, b, _folder, user) = paired("failed_change").await?;
    let project = a.project_owned_by(user).await?.expect("A's project");
    let on_b = b
        .repositories
        .projects
        .find_by_id(&project.id)
        .await?
        .expect("project on B");
    let mut described = on_b.clone();
    described.description = Some("written on B".to_string());
    b.repositories
        .projects
        .save(&described, &user, &Utc::now())
        .await?;
    let queue = b.repositories.automerge_sync().expect("a queue").queue();
    let row = queue.repository().find_pending_after(0, 10).await?[0].id;
    queue
        .repository()
        .record_failure(row, "disk full", Utc::now() + chrono::Duration::hours(1))
        .await?;

    a.rename(&project, "From A").await?;
    a.sync().await?;
    let report = b.sync().await?;
    assert_eq!(report.rebuilt_projects, [], "B's change is still waiting");
    assert_ne!(
        b.project_name(&project.id).await?.as_deref(),
        Some("From A")
    );

    queue.repository().mark_failed(row, "disk full").await?;
    let report = b.sync().await?;
    assert_eq!(report.rebuilt_projects, [project.id]);
    let report = a.sync().await?;
    assert_eq!(report.quarantined_changes, 0, "B signed what it repaired");
    for device in [&a, &b] {
        let project = device
            .repositories
            .projects
            .find_by_id(&project.id)
            .await?
            .expect("the project");
        assert_eq!(project.name, "From A");
        assert_eq!(project.description.as_deref(), Some("written on B"));
    }
    Ok(())
}

/// スマートフォンで選んだフォルダ。参照はパスではなく、ファイルは一覧・読み・書き・削除でしか扱えない
#[derive(Default)]
struct PhoneFolder {
    root: PathBuf,
    reads: Mutex<Vec<String>>,
    writes: Mutex<Vec<String>>,
    /// 名前がこれで終わるファイルは書けない
    refused: Mutex<Option<&'static str>>,
}

const PICKED: &str = "content://com.example.storage/tree/42";

impl PhoneFolder {
    fn taken(calls: &Mutex<Vec<String>>) -> Vec<String> {
        std::mem::take(&mut calls.lock().unwrap())
    }

    fn append(&self, path: &str, entries: &mut Vec<FolderEntry>) -> std::io::Result<()> {
        let dir = self.root.join(path);
        if !dir.exists() {
            return Ok(());
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let child = format!("{path}/{}", entry.file_name().to_string_lossy());
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                self.append(&child, entries)?;
            } else {
                let modified = metadata.modified()?.duration_since(std::time::UNIX_EPOCH);
                entries.push(FolderEntry {
                    path: child,
                    size: Some(metadata.len()),
                    modified: modified.ok().map(|since| since.as_millis() as i64),
                });
            }
        }
        Ok(())
    }
}

impl FolderStore for PhoneFolder {
    fn list(&self, folder: &Path, path: &str) -> PlatformResult<Vec<FolderEntry>> {
        assert_eq!(folder, Path::new(PICKED));
        let mut entries = Vec::new();
        self.append(path, &mut entries)?;
        Ok(entries)
    }

    fn read(&self, _folder: &Path, path: &str) -> PlatformResult<Option<Vec<u8>>> {
        self.reads.lock().unwrap().push(path.to_string());
        Ok(std::fs::read(self.root.join(path)).ok())
    }

    fn write(&self, _folder: &Path, path: &str, contents: &[u8]) -> PlatformResult<()> {
        if let Some(refused) = *self.refused.lock().unwrap()
            && path.ends_with(refused)
        {
            return Err(PlatformError::PermissionDenied("the folder"));
        }
        self.writes.lock().unwrap().push(path.to_string());
        let path = self.root.join(path);
        std::fs::create_dir_all(path.parent().expect("a parent"))?;
        Ok(std::fs::write(path, contents)?)
    }

    fn remove(&self, _folder: &Path, path: &str) -> PlatformResult<()> {
        let path = self.root.join(path);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
}

/// パソコンの A と、同じフォルダを参照でしか扱えない B。B が参加して A が承認するまで
async fn paired_with_a_phone(
    case: &str,
) -> Result<(Device, Device, Arc<PhoneFolder>, UserId), Box<dyn Error>> {
    let (a_dir, b_dir, folder) = dirs(case)?;
    let a = device(&a_dir).await?;
    let mut b = device(&b_dir).await?;
    let store = Arc::new(PhoneFolder {
        root: folder.clone(),
        ..Default::default()
    });
    b.repositories = b
        .repositories
        .with_folder_copies(LocalCopies::new(store.clone(), b_dir.join("cache")));
    account_facades::set_up_signing(&a.repositories, &a.store).await?;
    account_facades::set_sync_folder(&a.repositories, Some(folder)).await?;
    let user = a.primary_user().await?;
    a.sync().await?;

    let picked = PathBuf::from(PICKED);
    let candidates = account_facades::folder_users(&b.repositories, &picked).await?;
    assert_eq!(candidates.len(), 1);
    account_facades::join_folder_user(&b.repositories, &b.store, picked, &user, "Phone").await?;
    let pending = account_facades::pending_devices(&a.repositories).await?;
    assert_eq!(pending[0].device_name, "Phone");
    a.sync().await?;
    account_facades::approve_device(&a.repositories, &pending[0].device_id).await?;
    a.sync().await?;
    b.sync().await?;
    Ok((a, b, store, user))
}

#[tokio::test]
async fn a_phone_syncs_through_a_folder_that_has_no_path() -> TestResult {
    let (a, b, _store, user) = paired_with_a_phone("phone").await?;
    let project = a.project_owned_by(user).await?.expect("A's project");
    assert!(
        account_facades::pending_devices(&b.repositories)
            .await?
            .is_empty(),
        "B's own request went away when A approved it"
    );

    b.rename(&project, "From the phone").await?;
    b.sync().await?;
    assert_eq!(a.sync().await?.quarantined_changes, 0);
    assert_eq!(
        a.project_name(&project.id).await?.as_deref(),
        Some("From the phone")
    );
    let renamed = a.project_owned_by(user).await?.expect("A's project");
    a.rename(&renamed, "From the desktop").await?;
    a.sync().await?;
    b.sync().await?;
    assert_eq!(
        b.project_name(&project.id).await?.as_deref(),
        Some("From the desktop")
    );
    Ok(())
}

#[tokio::test]
async fn a_phone_only_moves_the_files_that_changed() -> TestResult {
    let (_a, b, store, _user) = paired_with_a_phone("phone_unchanged").await?;
    b.sync().await?;
    PhoneFolder::taken(&store.reads);
    PhoneFolder::taken(&store.writes);
    b.sync().await?;
    assert_eq!(PhoneFolder::taken(&store.reads), [] as [&str; 0]);
    assert_eq!(PhoneFolder::taken(&store.writes), [] as [&str; 0]);

    // 写しは消えてもよい。読み直し、足りないものを送り直す
    std::fs::remove_dir_all(store.root.with_file_name("b").join("cache"))?;
    let report = b.sync().await?;
    assert_eq!(report.applied_changes, 0);
    assert_ne!(PhoneFolder::taken(&store.reads), [] as [&str; 0]);
    Ok(())
}

#[tokio::test]
async fn a_change_counts_as_unsent_until_the_phone_wrote_it_to_the_folder() -> TestResult {
    let (_a, b, store, user) = paired_with_a_phone("phone_unsent").await?;
    let unsent = async || project_sharing_facades::unsent_projects(&b.repositories, &[]).await;
    b.sync().await?;
    assert!(unsent().await?.is_empty());

    let project = b.project_owned_by(user).await?.expect("the project");
    b.rename(&project, "Changed").await?;
    *store.refused.lock().unwrap() = Some(".automerge");
    assert!(b.sync().await.is_err());
    assert!(unsent().await?.contains(&project.id));

    *store.refused.lock().unwrap() = None;
    b.sync().await?;
    assert!(unsent().await?.is_empty());
    Ok(())
}
