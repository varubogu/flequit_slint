//! プロジェクトの共有の統合テスト: 所有者 A と、別の②の C が共有フォルダで 1 つのプロジェクトを共有する
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`「プロジェクトの共有」

use std::collections::HashMap;
use std::error::Error;
use std::path::Path;
use std::sync::Mutex;

use chrono::Utc;
use flequit_core::facades::project_sharing_facades::{self as sharing, SharedFolder};
use flequit_core::facades::{account_facades, initialization_facades};
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure::{InfrastructureRepositories, UnifiedConfig};
use flequit_model::models::task_projects::project::Project;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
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
}

struct Person {
    repositories: InfrastructureRepositories,
    _store: MemoryStore,
    user: UserId,
}

async fn person(dir: &Path) -> Result<Person, Box<dyn Error>> {
    std::fs::create_dir_all(dir)?;
    let automerge_dir = TestPathGenerator::create_automerge_dir(dir)?;
    let config = UnifiedConfig::new(true, true, true)
        .with_storage_paths(dir.join("flequit.sqlite"), automerge_dir);
    let repositories = InfrastructureRepositories::setup_with_sqlite_and_automerge(config).await?;
    let account = initialization_facades::load_current_account(&repositories)
        .await?
        .expect("an account");
    let user = account.primary_user().expect("a user").user_id;
    let store = MemoryStore::default();
    account_facades::set_up_signing(&repositories, &store).await?;
    Ok(Person {
        repositories,
        _store: store,
        user,
    })
}

impl Person {
    async fn own_project(&self) -> Result<Project, Box<dyn Error>> {
        Ok(self
            .repositories
            .projects
            .find_all()
            .await?
            .into_iter()
            .find(|project| project.owner_id == Some(self.user))
            .expect("an own project"))
    }

    async fn project(&self, id: &ProjectId) -> Result<Option<Project>, Box<dyn Error>> {
        Ok(self.repositories.projects.find_by_id(id).await?)
    }

    async fn rename(&self, id: &ProjectId, name: &str) -> TestResult {
        let mut project = self.project(id).await?.expect("the project");
        project.name = name.to_string();
        project.updated_by = self.user;
        project.updated_at = Utc::now();
        self.repositories
            .projects
            .save(&project, &self.user, &Utc::now())
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn an_invited_person_joins_and_edits_after_the_owner_approves() -> TestResult {
    let base = TestPathGenerator::generate_test_dir(file!(), "invite");
    let folder = base.join("shared");
    std::fs::create_dir_all(&folder)?;
    let a = person(&base.join("a")).await?;
    let c = person(&base.join("c")).await?;
    let project = a.own_project().await?;
    let shared = SharedFolder {
        project_id: project.id,
        folder: folder.clone(),
    };

    let code = sharing::share_project(&a.repositories, &project.id, &folder).await?;
    assert!(
        sharing::share_project(&c.repositories, &project.id, &folder)
            .await
            .is_err(),
        "only the owner shares"
    );

    let (joined, fingerprint_on_c) =
        sharing::join_with_invite(&c.repositories, &code, &folder).await?;
    assert_eq!(joined, project.id);
    assert_eq!(
        c.project(&project.id).await?.map(|p| p.name),
        Some(project.name.clone()),
        "C reads the project before approval"
    );

    // 承認の前の C の変更は A の端末で保留になる
    c.rename(&project.id, "Before approval").await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    let report = sharing::sync_shared(&a.repositories, &shared).await?;
    assert!(report.quarantined_changes > 0);
    assert_eq!(
        a.project(&project.id).await?.map(|p| p.name),
        Some(project.name.clone())
    );

    let requests = sharing::member_requests(&a.repositories, &shared).await?;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].user_id, c.user);
    assert_eq!(
        requests[0].fingerprint, fingerprint_on_c,
        "both screens show the same fingerprint"
    );
    sharing::approve_member(&a.repositories, &shared, &c.user, MemberRole::Editor).await?;
    assert!(
        sharing::member_requests(&a.repositories, &shared)
            .await?
            .is_empty()
    );

    // 承認の後は、保留していた変更も新しい変更も届く
    let report = sharing::sync_shared(&a.repositories, &shared).await?;
    assert_eq!(report.quarantined_changes, 0);
    assert_eq!(
        a.project(&project.id).await?.map(|p| p.name).as_deref(),
        Some("Before approval")
    );
    sharing::sync_shared(&c.repositories, &shared).await?;
    let members = sharing::members(&c.repositories, &project.id).await?;
    assert_eq!(
        members
            .iter()
            .map(|m| (m.user_id, m.role))
            .collect::<Vec<_>>(),
        [(a.user, MemberRole::Owner), (c.user, MemberRole::Editor)]
    );
    c.rename(&project.id, "From C").await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    sharing::sync_shared(&a.repositories, &shared).await?;
    assert_eq!(
        a.project(&project.id).await?.map(|p| p.name).as_deref(),
        Some("From C")
    );

    // 閲覧者にすると、C の以後の変更は拒まれる
    sharing::set_member_role(
        &a.repositories,
        &project.id,
        &c.user,
        Some(MemberRole::Viewer),
    )
    .await?;
    sharing::sync_shared(&a.repositories, &shared).await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    c.rename(&project.id, "As viewer").await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    let report = sharing::sync_shared(&a.repositories, &shared).await?;
    assert!(report.quarantined_changes > 0);
    assert_eq!(
        a.project(&project.id).await?.map(|p| p.name).as_deref(),
        Some("From C")
    );
    Ok(())
}

#[tokio::test]
async fn an_invite_code_for_someone_else_is_refused() -> TestResult {
    let base = TestPathGenerator::generate_test_dir(file!(), "impostor");
    let folder = base.join("shared");
    std::fs::create_dir_all(&folder)?;
    let a = person(&base.join("a")).await?;
    let mallory = person(&base.join("m")).await?;
    let c = person(&base.join("c")).await?;
    let project = a.own_project().await?;
    let code = sharing::share_project(&a.repositories, &project.id, &folder).await?;

    // 招待コードは A の起点を指す。別の起点のフォルダ（Mallory のもの）では参加しない
    let other = base.join("other");
    std::fs::create_dir_all(&other)?;
    let mallory_project = mallory.own_project().await?;
    sharing::share_project(&mallory.repositories, &mallory_project.id, &other).await?;
    assert!(
        sharing::join_with_invite(&c.repositories, &code, &other)
            .await
            .is_err()
    );
    assert!(
        sharing::join_with_invite(&c.repositories, "FLQ1-NOTACODE", &folder)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn a_change_after_sending_marks_the_project_unsent() -> TestResult {
    let base = TestPathGenerator::generate_test_dir(file!(), "unsent");
    let folder = base.join("shared");
    std::fs::create_dir_all(&folder)?;
    let a = person(&base.join("a")).await?;
    let project = a.own_project().await?;
    let shared = [SharedFolder {
        project_id: project.id,
        folder: folder.clone(),
    }];
    assert!(
        sharing::unsent_projects(&a.repositories, &shared)
            .await?
            .contains(&project.id)
    );
    sharing::share_project(&a.repositories, &project.id, &folder).await?;
    assert!(
        sharing::unsent_projects(&a.repositories, &shared)
            .await?
            .is_empty()
    );
    a.rename(&project.id, "Changed").await?;
    assert!(
        sharing::unsent_projects(&a.repositories, &shared)
            .await?
            .contains(&project.id)
    );
    sharing::sync_shared(&a.repositories, &shared[0]).await?;
    assert!(
        sharing::unsent_projects(&a.repositories, &shared)
            .await?
            .is_empty()
    );
    Ok(())
}
