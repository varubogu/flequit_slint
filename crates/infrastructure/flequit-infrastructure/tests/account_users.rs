//! ①（マシンユーザーアカウント）に②（公開用ユーザーアカウント）を登録した記録の統合テスト
//!
//! 実際の SQLite と Automerge を `.tmp/tests` 配下に作り、初回起動での登録、
//! 旧形式の①からの移し替え、②の表示名の変更を確かめる。
//!
//! 設計: `docs/ja/develop/design/data/authentication.md`

use std::error::Error;

use chrono::Utc;
use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::{account_facades, initialization_facades, user_facades};
use flequit_infrastructure::{InfrastructureRepositories, UnifiedConfig};
use flequit_model::models::accounts::account::Account;
use flequit_model::models::accounts::account_user::AuthMethod;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{AccountId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_repository::repositories::project_repository_trait::ProjectRepository;
use flequit_testing::TestPathGenerator;
use flequit_types::errors::service_error::ServiceError;

type TestResult = Result<(), Box<dyn Error>>;

fn test_dir(case: &str) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let dir = TestPathGenerator::generate_test_dir(file!(), case);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// `dir` のストレージを開く。同じ `dir` で開き直すと前回の内容が読める
async fn open(dir: &std::path::Path) -> Result<InfrastructureRepositories, Box<dyn Error>> {
    let automerge_dir = TestPathGenerator::create_automerge_dir(dir)?;
    let config = UnifiedConfig::new(true, true, true)
        .with_storage_paths(dir.join("flequit.sqlite"), automerge_dir);
    InfrastructureRepositories::setup_with_sqlite_and_automerge(config).await
}

async fn current_account(
    repositories: &InfrastructureRepositories,
) -> Result<Account, Box<dyn Error>> {
    Ok(initialization_facades::load_current_account(repositories)
        .await?
        .expect("the first start creates an account"))
}

#[tokio::test]
async fn the_first_start_registers_one_local_user() -> TestResult {
    let repositories = open(&test_dir("first_start")?).await?;

    let account = current_account(&repositories).await?;
    assert_eq!(account.users.len(), 1);
    let registration = &account.users[0];
    assert_eq!(registration.auth_method, AuthMethod::Local);
    // 旧項目は古い版のアプリのために同じ②を指したまま
    assert_eq!(registration.user_id, account.user_id);

    let registered = account_facades::list_registered_users(&repositories).await?;
    assert_eq!(registered.len(), 1);
    let user = registered[0].user.as_ref().expect("the local user exists");
    assert_eq!(user.id, registration.user_id);
    Ok(())
}

#[tokio::test]
async fn loading_again_keeps_the_same_registration() -> TestResult {
    let dir = test_dir("idempotent")?;
    let first = current_account(&open(&dir).await?).await?;
    let again = current_account(&open(&dir).await?).await?;

    assert_eq!(again.id, first.id);
    assert_eq!(again.users, first.users);
    Ok(())
}

#[tokio::test]
async fn an_account_from_before_registrations_is_moved_over() -> TestResult {
    let dir = test_dir("legacy")?;
    let repositories = open(&dir).await?;
    let now = Utc::now();
    let user_id = UserId::new();
    repositories
        .users
        .save(
            &User {
                id: user_id,
                handle_id: "legacy_user".to_string(),
                display_name: "Legacy".to_string(),
                email: None,
                avatar_url: None,
                bio: None,
                timezone: None,
                is_active: true,
                created_at: now,
                updated_at: now,
                deleted: false,
                updated_by: user_id,
                signing_root: None,
                signing_keys: Vec::new(),
            },
            &user_id,
            &now,
        )
        .await?;
    let account_id = AccountId::new();
    repositories
        .accounts
        .save(
            &Account {
                id: account_id,
                user_id,
                email: Some("me@example.com".to_string()),
                display_name: Some("Local Account".to_string()),
                avatar_url: None,
                provider: "local".to_string(),
                provider_id: Some("local_account".to_string()),
                is_active: true,
                created_at: now,
                updated_at: now,
                deleted: false,
                updated_by: user_id,
                users: Vec::new(),
            },
            &user_id,
            &now,
        )
        .await?;

    let account = current_account(&repositories).await?;
    assert_eq!(account.id, account_id);
    assert_eq!(account.users.len(), 1);
    assert_eq!(account.users[0].user_id, user_id);
    assert_eq!(account.users[0].auth_method, AuthMethod::Local);
    assert_eq!(account.users[0].email.as_deref(), Some("me@example.com"));

    // 移し替えは保存されている
    let reopened = current_account(&open(&dir).await?).await?;
    assert_eq!(reopened.users, account.users);
    Ok(())
}

#[tokio::test]
async fn a_registered_user_can_be_renamed() -> TestResult {
    let repositories = open(&test_dir("rename")?).await?;
    let user_id = current_account(&repositories).await?.users[0].user_id;

    account_facades::rename_registered_user(&repositories, &user_id, "  Alice  ").await?;

    let registered = account_facades::list_registered_users(&repositories).await?;
    let user = registered[0].user.as_ref().expect("the user exists");
    assert_eq!(user.display_name, "Alice");
    Ok(())
}

#[tokio::test]
async fn an_empty_name_and_an_unregistered_user_are_refused() -> TestResult {
    let repositories = open(&test_dir("refused")?).await?;
    let user_id = current_account(&repositories).await?.users[0].user_id;

    assert!(matches!(
        account_facades::rename_registered_user(&repositories, &user_id, "   ").await,
        Err(ServiceError::ValidationError(_))
    ));
    assert!(matches!(
        account_facades::rename_registered_user(&repositories, &UserId::new(), "Mallory").await,
        Err(ServiceError::Forbidden(_))
    ));
    Ok(())
}

#[tokio::test]
async fn only_a_registered_user_profile_can_be_updated() -> TestResult {
    let repositories = open(&test_dir("update_user")?).await?;
    let user_id = current_account(&repositories).await?.users[0].user_id;
    let mut own = repositories
        .users
        .find_by_id(&user_id)
        .await?
        .expect("the local user exists");
    own.bio = Some("hello".to_string());
    assert!(user_facades::update_user(&repositories, &own).await?);

    // 同じ内容でも、この端末に登録していない②は書き換えられない（なりすまし）
    let mut other = own.clone();
    other.id = UserId::new();
    other.handle_id = "someone_else".to_string();
    assert!(matches!(
        user_facades::update_user(&repositories, &other).await,
        Err(ServiceError::Forbidden(_))
    ));
    Ok(())
}

/// 起動時は木の読み込みと①の読み込みが並行して走る。どちらも初期データが無ければ作るため、
/// 直列にしないと「My Tasks」と②が 2 つできていた
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn loading_at_the_same_time_creates_the_first_data_once() -> TestResult {
    let repositories = &open(&test_dir("concurrent_first_start")?).await?;

    let (trees, account, all) = tokio::join!(
        initialization_facades::load_all_project_trees(repositories),
        initialization_facades::load_current_account(repositories),
        initialization_facades::load_all_account(repositories),
    );
    trees?;
    account?;
    all?;

    assert_eq!(repositories.users().find_all().await?.len(), 1);
    assert_eq!(repositories.accounts().find_all().await?.len(), 1);
    let projects = repositories.projects().find_all().await?;
    assert_eq!(projects.len(), 1);
    let lists = repositories.task_lists().find_all(&projects[0].id).await?;
    assert_eq!(lists.len(), 1);
    Ok(())
}
