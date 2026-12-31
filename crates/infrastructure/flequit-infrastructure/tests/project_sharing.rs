//! プロジェクトの共有の統合テスト: 所有者 A と、別の②の C が共有フォルダで 1 つのプロジェクトを共有する
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`「プロジェクトの共有」

use std::collections::{HashMap, HashSet};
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
    fn delete_secret(&self, name: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(name);
        Ok(())
    }
}

struct Person {
    repositories: InfrastructureRepositories,
    store: MemoryStore,
    user: UserId,
}

async fn person(dir: &Path) -> Result<Person, Box<dyn Error>> {
    let person = new_device(dir).await?;
    account_facades::set_up_signing(&person.repositories, &person.store).await?;
    Ok(person)
}

/// 署名の鍵をまだ持たない端末
async fn new_device(dir: &Path) -> Result<Person, Box<dyn Error>> {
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
    Ok(Person {
        repositories,
        store,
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

    async fn name_of(&self, id: &ProjectId) -> Result<Option<String>, Box<dyn Error>> {
        Ok(self.project(id).await?.map(|project| project.name))
    }

    /// 自分の端末どうしの同期フォルダと同期する
    async fn sync_own(&self) -> TestResult {
        account_facades::sync_folder_now(&self.repositories, &HashSet::new(), true).await?;
        Ok(())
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

/// `who` が招待コードで参加し、`owner` が編集者として承認して、変更が行き渡るまで
async fn invite(owner: &Person, who: &Person, shared: &SharedFolder) -> TestResult {
    let code = sharing::invite_code(&owner.repositories, &shared.project_id).await?;
    sharing::join_with_invite(&who.repositories, &code, &shared.folder).await?;
    sharing::approve_member(&owner.repositories, shared, &who.user, MemberRole::Editor).await?;
    sharing::sync_shared(&who.repositories, shared).await?;
    Ok(())
}

/// A が所有し、`count` 人が編集者として参加したプロジェクト
async fn shared_with(
    base: &Path,
    count: usize,
) -> Result<(Person, Vec<Person>, SharedFolder), Box<dyn Error>> {
    let folder = base.join("shared");
    std::fs::create_dir_all(&folder)?;
    let owner = person(&base.join("owner")).await?;
    let shared = SharedFolder {
        project_id: owner.own_project().await?.id,
        folder,
    };
    sharing::share_project(&owner.repositories, &shared.project_id, &shared.folder).await?;
    let mut members = Vec::new();
    for index in 0..count {
        let member = person(&base.join(format!("member{index}"))).await?;
        invite(&owner, &member, &shared).await?;
        members.push(member);
    }
    Ok((owner, members, shared))
}

#[tokio::test]
async fn members_accept_each_others_changes() -> TestResult {
    let base = TestPathGenerator::generate_test_dir(file!(), "three");
    let (_a, members, shared) = shared_with(&base, 2).await?;
    let [c, d] = &members[..] else { unreachable!() };
    let project = shared.project_id;

    c.rename(&project, "From C").await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    let report = sharing::sync_shared(&d.repositories, &shared).await?;
    assert_eq!(report.quarantined_changes, 0);
    assert_eq!(
        d.project(&project).await?.map(|p| p.name).as_deref(),
        Some("From C"),
        "D learned C's keys from the owner"
    );
    Ok(())
}

#[tokio::test]
async fn a_member_leaves_and_can_be_invited_again() -> TestResult {
    let base = TestPathGenerator::generate_test_dir(file!(), "leave");
    let (a, members, shared) = shared_with(&base, 1).await?;
    let c = &members[0];
    let project = shared.project_id;
    assert!(
        sharing::leave_project(&a.repositories, &shared)
            .await
            .is_err(),
        "the owner hands the project over first"
    );

    // 閲覧者でも退出できる
    sharing::set_member_role(&a.repositories, &project, &c.user, Some(MemberRole::Viewer)).await?;
    sharing::sync_shared(&a.repositories, &shared).await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    sharing::leave_project(&c.repositories, &shared).await?;
    let summary = sharing::project_summary(&c.repositories, &project)
        .await?
        .expect("the project stays on the device");
    assert!(summary.has_left);

    let report = sharing::sync_shared(&a.repositories, &shared).await?;
    assert_eq!(report.quarantined_changes, 0, "leaving is accepted");
    let ids = |members: Vec<sharing::MemberView>| -> Vec<UserId> {
        members.into_iter().map(|member| member.user_id).collect()
    };
    assert_eq!(
        ids(sharing::members(&a.repositories, &project).await?),
        [a.user]
    );

    // 退出した後の変更は届かない
    let before = a.name_of(&project).await?;
    c.rename(&project, "After leaving").await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    let report = sharing::sync_shared(&a.repositories, &shared).await?;
    assert!(report.quarantined_changes > 0);
    assert_eq!(a.name_of(&project).await?, before);

    invite(&a, c, &shared).await?;
    assert_eq!(
        ids(sharing::members(&a.repositories, &project).await?),
        [a.user, c.user]
    );
    assert!(
        !sharing::project_summary(&c.repositories, &project)
            .await?
            .expect("the project")
            .has_left
    );
    Ok(())
}

#[tokio::test]
async fn the_owner_hands_the_project_over_and_everyone_follows() -> TestResult {
    let base = TestPathGenerator::generate_test_dir(file!(), "handover");
    let (a, members, shared) = shared_with(&base, 2).await?;
    let [b, c] = &members[..] else { unreachable!() };
    let project = shared.project_id;

    let stranger = UserId::new();
    for (person, target) in [(b, &c.user), (&a, &a.user), (&a, &stranger)] {
        assert!(
            sharing::transfer_ownership(&person.repositories, &shared, target)
                .await
                .is_err()
        );
    }
    sharing::transfer_ownership(&a.repositories, &shared, &b.user).await?;
    sharing::sync_shared(&b.repositories, &shared).await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    for person in [&a, b, c] {
        assert_eq!(
            person.project(&project).await?.and_then(|p| p.owner_id),
            Some(b.user)
        );
        let views = sharing::members(&person.repositories, &project).await?;
        assert_eq!(
            (views[0].user_id, views[0].role),
            (b.user, MemberRole::Owner)
        );
        assert_eq!(views.len(), 3, "the former owner stays as a member");
    }
    assert!(
        sharing::invite_code(&a.repositories, &project)
            .await
            .is_err()
    );

    // 前の所有者は編集できるが、メンバーは変えられない。新しい所有者の変更は C にも届く
    a.rename(&project, "From the former owner").await?;
    sharing::sync_shared(&a.repositories, &shared).await?;
    let report = sharing::sync_shared(&b.repositories, &shared).await?;
    assert_eq!(report.quarantined_changes, 0);
    assert_eq!(
        b.name_of(&project).await?.as_deref(),
        Some("From the former owner")
    );
    assert!(
        sharing::set_member_role(&a.repositories, &project, &c.user, None)
            .await
            .is_err()
    );

    // 引き継いだ後なら退出できる
    sharing::leave_project(&a.repositories, &shared).await?;
    sharing::sync_shared(&b.repositories, &shared).await?;
    b.rename(&project, "From the new owner").await?;
    sharing::sync_shared(&b.repositories, &shared).await?;
    let report = sharing::sync_shared(&c.repositories, &shared).await?;
    assert_eq!(report.quarantined_changes, 0);
    assert_eq!(
        c.name_of(&project).await?.as_deref(),
        Some("From the new owner")
    );

    // 新しい所有者の招待で入る人は、前の所有者（退出済み）の履歴ごと受け取れる
    let d = person(&base.join("d")).await?;
    invite(b, &d, &shared).await?;
    let report = sharing::sync_shared(&d.repositories, &shared).await?;
    assert_eq!(report.quarantined_changes, 0);
    assert_eq!(
        d.name_of(&project).await?.as_deref(),
        Some("From the new owner")
    );
    d.rename(&project, "From D").await?;
    sharing::sync_shared(&d.repositories, &shared).await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    assert_eq!(c.name_of(&project).await?.as_deref(), Some("From D"));
    Ok(())
}

#[tokio::test]
async fn a_members_second_device_gets_the_shared_project() -> TestResult {
    let base = TestPathGenerator::generate_test_dir(file!(), "second_device");
    let (a, members, shared) = shared_with(&base, 1).await?;
    let c = &members[0];
    let project = shared.project_id;

    // C の 2 台目は、C の同期フォルダに参加して承認される
    let own = base.join("own");
    std::fs::create_dir_all(&own)?;
    account_facades::set_sync_folder(&c.repositories, Some(own.clone())).await?;
    c.sync_own().await?;
    let c2 = new_device(&base.join("c2")).await?;
    assert_eq!(
        account_facades::folder_users(&c2.repositories, &own)
            .await?
            .iter()
            .map(|user| user.user_id)
            .collect::<Vec<_>>(),
        [c.user],
        "the owner of the shared project is not offered as this user"
    );
    account_facades::join_folder_user(&c2.repositories, &c2.store, own, &c.user, "C2").await?;
    c.sync_own().await?;
    let pending = account_facades::pending_devices(&c.repositories).await?;
    account_facades::approve_device(&c.repositories, &pending[0].device_id).await?;
    c.sync_own().await?;
    c2.sync_own().await?;
    assert_eq!(
        c2.name_of(&project).await?,
        a.name_of(&project).await?,
        "the project comes through C's own sync folder"
    );
    let rename = async |name: &str| -> TestResult {
        let mut renamed = c2.project(&project).await?.expect("the project");
        renamed.name = name.to_string();
        renamed.updated_by = c.user;
        renamed.updated_at = Utc::now();
        c2.repositories
            .projects
            .save(&renamed, &c.user, &Utc::now())
            .await?;
        Ok(())
    };

    // 共有フォルダを選ばなくても、1 台目を通して A と行き来する
    rename("From C2").await?;
    c2.sync_own().await?;
    c.sync_own().await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    let report = sharing::sync_shared(&a.repositories, &shared).await?;
    assert_eq!(report.quarantined_changes, 0);
    assert_eq!(a.name_of(&project).await?.as_deref(), Some("From C2"));

    // 共有フォルダを選ぶと、直接届く
    assert_eq!(
        sharing::unlinked_projects(&c2.repositories, &[]).await?,
        [(project, "From C2".to_string())]
    );
    let empty = base.join("empty");
    std::fs::create_dir_all(&empty)?;
    assert!(
        sharing::link_shared_folder(&c2.repositories, &project, &empty)
            .await
            .is_err()
    );
    sharing::link_shared_folder(&c2.repositories, &project, &shared.folder).await?;
    assert!(
        sharing::unlinked_projects(&c2.repositories, std::slice::from_ref(&shared))
            .await?
            .is_empty()
    );
    rename("Straight from C2").await?;
    sharing::sync_shared(&c2.repositories, &shared).await?;
    sharing::sync_shared(&a.repositories, &shared).await?;
    assert_eq!(
        a.name_of(&project).await?.as_deref(),
        Some("Straight from C2")
    );

    // 1 台目で退出したことは、2 台目にも伝わる
    c.sync_own().await?;
    sharing::sync_shared(&c.repositories, &shared).await?;
    sharing::leave_project(&c.repositories, &shared).await?;
    c.sync_own().await?;
    c2.sync_own().await?;
    assert!(
        sharing::project_summary(&c2.repositories, &project)
            .await?
            .expect("the project")
            .has_left
    );
    assert!(
        sharing::unlinked_projects(&c2.repositories, &[])
            .await?
            .is_empty()
    );
    Ok(())
}
