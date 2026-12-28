use crate::InfrastructureRepositoriesTrait;
use flequit_model::models::accounts::account::Account;
use flequit_model::models::accounts::account_user::{AccountUser, AuthMethod};
use flequit_model::models::task_projects::project::{Project, ProjectTree};
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{AccountId, ProjectId, TaskListId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_repository::repositories::project_repository_trait::ProjectRepository;
use flequit_types::errors::service_error::ServiceError;

pub struct InitializedResult {
    pub accounts: Vec<Account>,
    pub projects: Vec<ProjectTree>,
}

const DEFAULT_LOCAL_USER_HANDLE_BASE: &str = "local_user";
const DEFAULT_LOCAL_USER_DISPLAY_NAME: &str = "Local user";
const DEFAULT_LOCAL_ACCOUNT_DISPLAY_NAME: &str = "Local Account";
const DEFAULT_LOCAL_ACCOUNT_PROVIDER: &str = "local";
const DEFAULT_LOCAL_ACCOUNT_PROVIDER_ID_BASE: &str = "local_account";
const DEFAULT_LOCAL_USER_TIMEZONE: &str = "UTC";
const DEFAULT_PROJECT_NAME: &str = "My Tasks";
const DEFAULT_TASK_LIST_NAME: &str = "Inbox";

fn select_current_account(accounts: &[Account]) -> Option<Account> {
    accounts
        .iter()
        .find(|account| account.is_active && !account.deleted)
        .cloned()
        .or_else(|| {
            accounts
                .iter()
                .filter(|account| !account.deleted)
                .max_by_key(|account| account.created_at)
                .cloned()
        })
        .or_else(|| {
            accounts
                .iter()
                .max_by_key(|account| account.created_at)
                .cloned()
        })
}

fn select_primary_user(users: &[User]) -> Option<User> {
    users
        .iter()
        .find(|user| user.is_active && !user.deleted)
        .cloned()
        .or_else(|| users.iter().find(|user| !user.deleted).cloned())
        .or_else(|| users.iter().max_by_key(|user| user.created_at).cloned())
}

/// ①の既定の②。登録がまだ無い（移行前の）①は旧項目の `user_id` を使う
fn account_primary_user_id(account: &Account) -> UserId {
    account
        .primary_user()
        .map_or(account.user_id, |registration| registration.user_id)
}

fn resolve_primary_user_id(users: &[User], accounts: &[Account]) -> Option<UserId> {
    if let Some(current_account) = select_current_account(accounts) {
        let user_id = account_primary_user_id(&current_account);
        if users.iter().any(|user| user.id == user_id && !user.deleted) {
            return Some(user_id);
        }
    }

    select_primary_user(users).map(|user| user.id).or_else(|| {
        select_current_account(accounts).map(|account| account_primary_user_id(&account))
    })
}

/// ①と②が 1 対 1 だった頃の①を、旧項目から 1 件の登録に移す
///
/// 移したかどうかを返す。登録がすでにある①は変えない。
fn migrate_legacy_registration(account: &mut Account, now: chrono::DateTime<chrono::Utc>) -> bool {
    if !account.users.is_empty() {
        return false;
    }
    let mut registration = AccountUser::local(account.user_id, 0, now);
    if account.provider != DEFAULT_LOCAL_ACCOUNT_PROVIDER {
        registration.auth_method = AuthMethod::Server;
        registration.provider = Some(account.provider.clone());
    }
    registration.email = account.email.clone();
    account.users.push(registration);
    account.updated_at = now;
    true
}

fn build_unique_user_handle(users: &[User], base: &str) -> String {
    if !users.iter().any(|user| user.handle_id == base) {
        return base.to_string();
    }

    let mut suffix: usize = 1;
    loop {
        let candidate = format!("{}_{}", base, suffix);
        if !users.iter().any(|user| user.handle_id == candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn build_unique_provider_id(accounts: &[Account], base: &str) -> String {
    if !accounts
        .iter()
        .any(|account| account.provider_id.as_deref() == Some(base))
    {
        return base.to_string();
    }

    let mut suffix: usize = 1;
    loop {
        let candidate = format!("{}_{}", base, suffix);
        if !accounts
            .iter()
            .any(|account| account.provider_id.as_deref() == Some(candidate.as_str()))
        {
            return candidate;
        }
        suffix += 1;
    }
}

/// 初期データの確認と作成を直列にする。起動時は木と①の読み込みが並行して走り、
/// どちらも「無ければ作る」ため、直列にしないと②とプロジェクトが重複する
static ENSURING_MINIMUM_DATA: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn ensure_minimum_data<R>(repositories: &R) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let _ensuring = ENSURING_MINIMUM_DATA.lock().await;

    let mut users = repositories.users().find_all().await?;
    let mut accounts = repositories.accounts().find_all().await?;
    let mut projects = repositories.projects().find_all().await?;

    let mut created_entities: Vec<String> = Vec::new();

    if users.iter().all(|user| user.deleted) {
        let now = chrono::Utc::now();
        let user_id = resolve_primary_user_id(&users, &accounts).unwrap_or_default();
        // 端末ごとに別のハンドルにする（同期フォルダで別の端末の②を取り込んだとき重ならないため）
        let base = format!(
            "{DEFAULT_LOCAL_USER_HANDLE_BASE}_{}",
            &user_id.to_string()[..8]
        );
        let handle_id = build_unique_user_handle(&users, &base);

        let default_user = User {
            id: user_id,
            handle_id,
            display_name: DEFAULT_LOCAL_USER_DISPLAY_NAME.to_string(),
            email: None,
            avatar_url: None,
            bio: None,
            timezone: Some(DEFAULT_LOCAL_USER_TIMEZONE.to_string()),
            is_active: true,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: user_id,
            signing_root: None,
            signing_keys: Vec::new(),
        };

        repositories
            .users()
            .save(&default_user, &user_id, &now)
            .await?;
        created_entities.push(format!("user({})", default_user.id));
        users.push(default_user);
    }

    if accounts.iter().all(|account| account.deleted) {
        let now = chrono::Utc::now();
        let user_id = resolve_primary_user_id(&users, &accounts).ok_or_else(|| {
            ServiceError::InternalError(
                "No user available for default account creation".to_string(),
            )
        })?;

        let default_account = Account {
            id: AccountId::new(),
            user_id,
            email: None,
            display_name: Some(DEFAULT_LOCAL_ACCOUNT_DISPLAY_NAME.to_string()),
            avatar_url: None,
            provider: DEFAULT_LOCAL_ACCOUNT_PROVIDER.to_string(),
            provider_id: Some(build_unique_provider_id(
                &accounts,
                DEFAULT_LOCAL_ACCOUNT_PROVIDER_ID_BASE,
            )),
            is_active: true,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: user_id,
            users: vec![AccountUser::local(user_id, 0, now)],
        };

        repositories
            .accounts()
            .save(&default_account, &user_id, &now)
            .await?;
        created_entities.push(format!("account({})", default_account.id));
        accounts.push(default_account);
    }

    for account in accounts.iter_mut().filter(|account| !account.deleted) {
        let now = chrono::Utc::now();
        if migrate_legacy_registration(account, now) {
            let user_id = account_primary_user_id(account);
            repositories
                .accounts()
                .save(account, &user_id, &now)
                .await?;
            created_entities.push(format!("account_user({})", user_id));
        }
    }

    if projects.iter().all(|project| project.deleted) {
        let now = chrono::Utc::now();
        let owner_user_id = resolve_primary_user_id(&users, &accounts).ok_or_else(|| {
            ServiceError::InternalError(
                "No user available for default project creation".to_string(),
            )
        })?;

        let next_order_index = projects
            .iter()
            .map(|project| project.order_index)
            .max()
            .map_or(0, |max_index| max_index + 1);

        let default_project = Project {
            id: ProjectId::new(),
            name: DEFAULT_PROJECT_NAME.to_string(),
            description: None,
            color: None,
            order_index: next_order_index,
            is_archived: false,
            status: None,
            owner_id: Some(owner_user_id),
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: owner_user_id,
        };

        repositories
            .projects()
            .save(&default_project, &owner_user_id, &now)
            .await?;
        created_entities.push(format!("project({})", default_project.id));
        projects.push(default_project);
    }

    // A task must belong to a list, so a project without one cannot receive any
    // tasks at all. Give every live project a default list so the app is usable
    // immediately after a fresh install. Someone else's project is left alone: each
    // member would add their own list, and a viewer may not add one at all.
    let owner_user_id = resolve_primary_user_id(&users, &accounts);
    if let Some(owner_user_id) = owner_user_id {
        let now = chrono::Utc::now();
        let own = projects.iter().filter(|project| {
            !project.deleted && project.owner_id.is_none_or(|owner| owner == owner_user_id)
        });
        for project in own {
            let existing = repositories.task_lists().find_all(&project.id).await?;
            if existing.iter().any(|list| !list.deleted) {
                continue;
            }

            let default_list = TaskList {
                id: TaskListId::new(),
                project_id: project.id,
                name: DEFAULT_TASK_LIST_NAME.to_string(),
                description: None,
                color: None,
                order_index: 0,
                is_archived: false,
                created_at: now,
                updated_at: now,
                deleted: false,
                updated_by: owner_user_id,
            };

            repositories
                .task_lists()
                .save(&project.id, &default_list, &owner_user_id, &now)
                .await?;
            created_entities.push(format!("task_list({})", default_list.id));
        }
    }

    if created_entities.is_empty() {
        tracing::info!(target: "services::initialization", "Initial data check completed (no changes)");
    } else {
        tracing::info!(
            target: "services::initialization",
            created = ?created_entities,
            "Initial data created"
        );
    }

    Ok(())
}

pub async fn load_all_data<R>(repositories: &R) -> Result<InitializedResult, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    // 他のservice関数を組み合わせて全データを取得
    let accounts = load_all_account(repositories).await?;
    let project_trees = load_all_project_trees(repositories).await?;

    Ok(InitializedResult {
        accounts,
        projects: project_trees,
    })
}

pub async fn load_current_account<R>(repositories: &R) -> Result<Option<Account>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    ensure_minimum_data(repositories).await?;

    let accounts = repositories.accounts().find_all().await?;
    Ok(select_current_account(&accounts))
}

pub async fn load_all_project_trees<R>(repositories: &R) -> Result<Vec<ProjectTree>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    ensure_minimum_data(repositories).await?;

    // 1. 全プロジェクトを取得
    let projects = repositories.projects().find_all().await?;

    let mut project_trees = Vec::new();

    // 2. 各プロジェクトに対してTaskListTreeを取得してProjectTreeを構築
    for project in projects {
        // タスクリストとタスクの木を取得
        let project_tasks =
            crate::services::task_tree_service::load_project_tasks(repositories, &project.id)
                .await?;

        let project_tree = ProjectTree {
            id: project.id,
            name: project.name,
            description: project.description,
            color: project.color,
            order_index: project.order_index,
            is_archived: project.is_archived,
            status: project.status,
            owner_id: project.owner_id,
            created_at: project.created_at,
            updated_at: project.updated_at,
            deleted: project.deleted,
            updated_by: project.updated_by,
            task_lists: project_tasks.task_lists,
            tasks: project_tasks.tasks,
        };

        project_trees.push(project_tree);
    }

    Ok(project_trees)
}

pub async fn load_all_account<R>(repositories: &R) -> Result<Vec<Account>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    ensure_minimum_data(repositories).await?;
    Ok(repositories.accounts().find_all().await?)
}
