//! ループバックで動く本物のサーバと、本物の保存を持つ端末

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::Response;
use chrono::Utc;
use flequit_core::facades::server_sync_facades::{
    self as server_sync, LoginOutcome, ServerLogin, ServerNotices, ServerSyncError,
    ServerSyncReport,
};
use flequit_core::facades::{account_facades, initialization_facades};
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure::{InfrastructureRepositories, UnifiedConfig};
use flequit_model::models::task_projects::project::Project;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_server::config::{LoginSettings, Registration};
use flequit_server::http;
use flequit_server::page_files::PageFiles;
use flequit_server::store::{StorageKey, Store};
use flequit_sync::AccessList;
pub use flequit_sync::ContentMode;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;

pub const EMAIL: &str = "person@example.com";
pub const PASSWORD: &str = "a long password";

/// サーバの運営者がする細工と、そのサーバに届いたもの
#[derive(Default)]
pub struct Tampering {
    /// 本物の代わりに見せるアクセスの一覧
    pub list: Mutex<Option<AccessList>>,
    /// 封をせずに送られた荷の要求
    pub readable_pushes: Mutex<usize>,
}

impl Tampering {
    async fn pass(self: Arc<Self>, request: Request, next: Next) -> Response {
        let path = request.uri().path().to_string();
        let (parts, body) = request.into_parts();
        let body = to_bytes(body, usize::MAX).await.unwrap();
        if path.ends_with("/items") && String::from_utf8_lossy(&body).contains(r#""readable""#) {
            *self.readable_pushes.lock().unwrap() += 1;
        }
        let answer = next.run(Request::from_parts(parts, Body::from(body))).await;
        let Some(list) = self.list.lock().unwrap().clone() else {
            return answer;
        };
        let (mut parts, body) = answer.into_parts();
        let body = to_bytes(body, usize::MAX).await.unwrap();
        let space = list.access.space.0.to_string();
        let mut json: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        if path == format!("/v1/spaces/{space}/access") {
            json["data"]["lists"] =
                serde_json::json!([
                    serde_json::from_str::<serde_json::Value>(&list.to_json()).unwrap()
                ]);
        } else if path == "/v1/sync/status" {
            let spaces = json["data"]["spaces"].as_array_mut().unwrap();
            let shown = spaces
                .iter_mut()
                .find(|shown| shown["space_id"] == space.as_str())
                .unwrap();
            shown["mode"] = list.access.content.as_str().into();
            shown["access_seq"] = list.seq.into();
        } else {
            return Response::from_parts(parts, Body::from(body));
        }
        parts.headers.remove("content-length");
        Response::from_parts(parts, Body::from(json.to_string()))
    }
}

pub struct Server {
    pub url: String,
    pub store: Store,
    pub content: ContentMode,
    pub tampering: Arc<Tampering>,
    task: JoinHandle<()>,
    port: u16,
    _dir: TempDir,
}

impl Server {
    pub async fn start(content: ContentMode) -> Self {
        let dir = TempDir::new().unwrap();
        // Windows の区切りの \ は、接続先の URL として読めない
        let path = dir.path().join("server.db").display().to_string();
        let database = format!("sqlite://{}?mode=rwc", path.replace('\\', "/"));
        let store = Store::connect(&database, StorageKey::from_bytes(&[7; 32]))
            .await
            .unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/");
        let tampering = Arc::default();
        let task = serve(listener, store.clone(), &url, content, &tampering).await;
        Self {
            url,
            store,
            content,
            tampering,
            task,
            port,
            _dir: dir,
        }
    }

    pub async fn stop(&mut self) {
        // 要求を待つところを止めても、開いている通知は残るため
        self.store.stop_notices();
        self.task.abort();
        let _ = (&mut self.task).await;
    }

    pub async fn resume(&mut self) {
        let listener = TcpListener::bind(("127.0.0.1", self.port)).await.unwrap();
        let store = self.store.clone();
        self.task = serve(listener, store, &self.url, self.content, &self.tampering).await;
    }
}

async fn serve(
    listener: TcpListener,
    store: Store,
    url: &str,
    content: ContentMode,
    tampering: &Arc<Tampering>,
) -> JoinHandle<()> {
    let url = Url::parse(url).unwrap();
    store.set_content_target(content).await.unwrap();
    let login = LoginSettings::passwords(Registration::Open);
    let router = http::router(store, url, login, Some(PageFiles::default()))
        .await
        .unwrap();
    let tampering = tampering.clone();
    let router = router.layer(middleware::from_fn(move |request, next| {
        tampering.clone().pass(request, next)
    }));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}

/// 同じテストを、サーバの両方の方式で走らせる
#[macro_export]
macro_rules! in_both_modes {
    ($($name:ident)*) => {
        mod readable {
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $name() {
                    super::$name($crate::support::ContentMode::Readable).await;
                }
            )*
        }

        mod sealed {
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $name() {
                    super::$name($crate::support::ContentMode::Sealed).await;
                }
            )*
        }
    };
}

#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, Vec<u8>>>);

impl SecretStore for MemoryStore {
    fn read_secret(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.lock().unwrap().get(name).cloned())
    }

    fn write_secret(&self, name: &str, secret: &[u8]) -> Result<(), String> {
        let mut secrets = self.0.lock().unwrap();
        secrets.insert(name.to_string(), secret.to_vec());
        Ok(())
    }

    fn delete_secret(&self, name: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(name);
        Ok(())
    }
}

impl MemoryStore {
    pub fn names(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }
}

pub struct Device {
    pub repositories: InfrastructureRepositories,
    pub store: MemoryStore,
    name: &'static str,
    email: &'static str,
    dir: TempDir,
}

impl Device {
    pub async fn new(name: &'static str) -> Self {
        Self::of(name, EMAIL).await
    }

    /// `email` のアカウントでログインする人の端末
    pub async fn of(name: &'static str, email: &'static str) -> Self {
        let dir = TempDir::new().unwrap();
        Self {
            repositories: open(dir.path()).await,
            store: MemoryStore::default(),
            name,
            email,
            dir,
        }
    }

    /// アプリを終えて、もう一度開く
    pub async fn restart(self) -> Self {
        let Self {
            repositories,
            store,
            name,
            email,
            dir,
        } = self;
        let has_saved = tokio::task::spawn_blocking(move || {
            repositories.stop_automerge_repo(Duration::from_secs(10))
        });
        assert!(has_saved.await.unwrap());
        let repositories = open(dir.path()).await;
        account_facades::activate_signing(&repositories, &store)
            .await
            .unwrap();
        Self {
            repositories,
            store,
            name,
            email,
            dir,
        }
    }

    pub fn automerge_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("automerge")
    }

    /// ログイン画面をブラウザで開いて入力するところまで行う。`page` は `authorize` か `register`
    pub async fn log_in(
        &self,
        server: &Server,
        page: &str,
    ) -> Result<LoginOutcome, ServerSyncError> {
        let login =
            server_sync::begin_login(&self.repositories, &server.url, self.name, None).await?;
        let url = login
            .page()
            .replace("/auth/authorize", &format!("/auth/{page}"));
        let email = self.email;
        let browser = tokio::task::spawn_blocking(move || submit(&url, email));
        let outcome = server_sync::finish_login(&self.repositories, &self.store, login).await;
        let shown = browser.await.unwrap();
        assert!(shown.contains("Flequit"), "{shown}");
        outcome
    }

    /// [`Self::log_in`] の、OS がアプリへ戻すアドレスを渡す端末（モバイル）の場合
    pub async fn log_in_on_a_phone(
        &self,
        server: &Server,
        page: &str,
    ) -> Result<LoginOutcome, ServerSyncError> {
        let redirect = Some("com.varubogu.flequit:/callback");
        let mut login =
            server_sync::begin_login(&self.repositories, &server.url, self.name, redirect).await?;
        let url = login
            .page()
            .replace("/auth/authorize", &format!("/auth/{page}"));
        let email = self.email;
        let answer = tokio::task::spawn_blocking(move || send_login(&url, email))
            .await
            .unwrap();
        let refresh = answer.headers()["refresh"].to_str().unwrap();
        let address = refresh.strip_prefix("0; url=").unwrap();
        assert!(!login.accept("com.varubogu.flequit:/callback?code=x&state=y"));
        assert!(login.accept(address));
        server_sync::finish_login(&self.repositories, &self.store, login).await
    }

    pub async fn sync(&self) -> Option<ServerSyncReport> {
        self.try_sync().await.unwrap()
    }

    pub async fn try_sync(&self) -> Result<Option<ServerSyncReport>, ServerSyncError> {
        server_sync::sync_now(&self.repositories, &self.store, &HashSet::new(), false).await
    }

    /// 更新の合図を受け取り始める
    pub async fn listen(&self) -> impl ServerNotices + use<> {
        server_sync::notices(&self.repositories, &self.store)
            .await
            .unwrap()
            .expect("the device is on a server")
    }

    pub async fn confirmation_code(&self) -> Option<String> {
        let status = server_sync::status(&self.repositories).await.unwrap();
        status.confirmation_code
    }

    pub async fn user(&self) -> UserId {
        let account = initialization_facades::load_current_account(&self.repositories)
            .await
            .unwrap()
            .unwrap();
        account.primary_user().unwrap().user_id
    }

    pub async fn put_on_server(&self, project: &ProjectId, on_server: bool) {
        server_sync::set_project_on_server(&self.repositories, &self.store, project, on_server)
            .await
            .unwrap();
    }

    /// 既定の②の、最初のプロジェクト
    pub async fn own_project(&self) -> Project {
        let user = self.user().await;
        let projects = self.repositories.projects.find_all().await.unwrap();
        projects
            .into_iter()
            .find(|project| project.owner_id == Some(user))
            .unwrap()
    }

    pub async fn project_name(&self, id: &ProjectId) -> Option<String> {
        let project = self.repositories.projects.find_by_id(id).await.unwrap();
        project.map(|project| project.name)
    }

    pub async fn rename(&self, id: &ProjectId, name: &str) {
        let user = self.user().await;
        let mut project = self
            .repositories
            .projects
            .find_by_id(id)
            .await
            .unwrap()
            .unwrap();
        project.name = name.into();
        project.updated_by = user;
        project.updated_at = Utc::now();
        self.repositories
            .projects
            .save(&project, &user, &Utc::now())
            .await
            .unwrap();
    }

    pub async fn has_unsent(&self) -> bool {
        !server_sync::unsent_projects(&self.repositories)
            .await
            .unwrap()
            .is_empty()
    }

    pub async fn set_up_signing(&self) -> String {
        account_facades::set_up_signing(&self.repositories, &self.store)
            .await
            .unwrap()
            .recovery_code
    }
}

pub async fn open(dir: &Path) -> InfrastructureRepositories {
    let automerge = dir.join("automerge");
    std::fs::create_dir_all(&automerge).unwrap();
    let config = UnifiedConfig::new(true, true, true)
        .with_storage_paths(dir.join("flequit.sqlite"), automerge);
    let repositories = InfrastructureRepositories::setup_with_sqlite_and_automerge(config)
        .await
        .unwrap();
    initialization_facades::load_current_account(&repositories)
        .await
        .unwrap();
    repositories
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .build()
        .into()
}

/// ログイン画面に入力して送る
fn send_login(page: &str, email: &str) -> ureq::http::Response<ureq::Body> {
    let page = Url::parse(page).unwrap();
    let mut fields: Vec<(String, String)> = page.query_pairs().into_owned().collect();
    fields.push(("email".into(), email.into()));
    fields.push(("password".into(), PASSWORD.into()));
    let mut action = page.clone();
    action.set_query(None);
    agent()
        .post(action.as_str())
        .header("Origin", page.origin().ascii_serialization())
        .send_form(fields)
        .unwrap()
}

/// ログイン画面に入力して送り、アプリへ戻った後に出た画面を返す
fn submit(page: &str, email: &str) -> String {
    let answer = send_login(page, email);
    let back = answer.headers()["location"].to_str().unwrap().to_string();
    agent()
        .get(&back)
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

/// A が登録してプロジェクトを載せ、B が参加して A が承認し、B に届くまで
pub async fn paired(server: &Server) -> (Device, Device, ProjectId) {
    let (a, b, project) = waiting(server).await;
    let code = b.confirmation_code().await.unwrap();
    let pending = server_sync::pending_devices(&a.repositories, &a.store)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].device_name, "B");
    assert_eq!(
        pending[0].confirmation_code, code,
        "both show the same code"
    );
    server_sync::approve_device(&a.repositories, &a.store, &pending[0].id, &code)
        .await
        .unwrap();
    a.sync().await;
    assert!(b.sync().await.is_some(), "B takes part once approved");
    assert_eq!(b.user().await, a.user().await);
    (a, b, project)
}

/// A が登録してプロジェクトを載せ、B が承認を待つところまで
pub async fn waiting(server: &Server) -> (Device, Device, ProjectId) {
    let a = Device::new("A").await;
    let outcome = a.log_in(server, "register").await.unwrap();
    assert!(
        matches!(outcome, LoginOutcome::Linked { new_keys: Some(_) }),
        "the first login makes the keys and shows the recovery key"
    );
    let project = a.own_project().await.id;
    a.put_on_server(&project, true).await;
    a.sync().await;

    let b = Device::new("B").await;
    let outcome = b.log_in(server, "authorize").await.unwrap();
    assert!(matches!(outcome, LoginOutcome::WaitingForApproval));
    for device in [&a, &b] {
        let page = server_sync::account_page(&device.repositories)
            .await
            .unwrap();
        assert!(page.starts_with("http://127.0.0.1:") && page.ends_with("/account"));
        assert!(!page.ends_with("//account"), "{page}");
    }
    (a, b, project)
}
