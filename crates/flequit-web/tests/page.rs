//! Runs the page headless against a server that is only pretended.
//!
//! One test only: the event loop exists once per process.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use flequit_infrastructure_web::{
    Transport, TransportError, TransportNotices, WebIdentity, connect,
};
use flequit_model::models::task_projects::project::Project;
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{ProjectId, TaskListId, UserId};
use flequit_ui::bindings::{Actions, AppState, Capabilities, SettingsState};
use flequit_web::Page;
use flequit_web_api::{
    ApproveBrowser, AskToJoin, Contents, Document, DocumentId, DocumentSummary, DocumentVersion,
    Documents, Edits, JoinRequest, JoinRequests, Logins, PreferencesContents, ProjectContents,
    ProjectEdit, WaitingBrowsers, WebAccess, WriteRequest, Written,
};
use slint::{ComponentHandle, Model};
use uuid::Uuid;

struct State {
    project: Project,
    list: TaskList,
    version: u32,
    tasks: Vec<String>,
    is_down: bool,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<State>>);

struct NoNotices;

impl TransportNotices for NoNotices {
    async fn changed(&mut self) -> bool {
        std::future::pending().await
    }
}

impl Fake {
    fn new(me: UserId) -> Self {
        let now = Utc::now();
        let project = Project {
            id: ProjectId::new(),
            name: "Trip".into(),
            description: None,
            color: None,
            order_index: 0,
            is_archived: false,
            status: None,
            owner_id: Some(me),
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: me,
        };
        let list = TaskList {
            id: TaskListId::new(),
            project_id: project.id,
            name: "Packing".into(),
            description: None,
            color: None,
            order_index: 0,
            is_archived: false,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: me,
        };
        Self(Arc::new(Mutex::new(State {
            project,
            list,
            version: 1,
            tasks: Vec::new(),
            is_down: false,
        })))
    }

    fn set_down(&self, is_down: bool) {
        self.0.lock().unwrap().is_down = is_down;
    }

    fn tasks(&self) -> Vec<String> {
        self.0.lock().unwrap().tasks.clone()
    }

    fn ask<T>(&self, answer: impl FnOnce(&mut State) -> T) -> Result<T, TransportError> {
        let mut state = self.0.lock().unwrap();
        match state.is_down {
            true => Err(TransportError::Unavailable("down".into())),
            false => Ok(answer(&mut state)),
        }
    }
}

fn version(of: u32) -> DocumentVersion {
    DocumentVersion(vec![of.to_string()])
}

fn user(id: UserId) -> User {
    let now = Utc::now();
    User {
        id,
        handle_id: "ann".into(),
        display_name: "Ann".into(),
        email: None,
        avatar_url: None,
        bio: None,
        timezone: None,
        is_active: true,
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: id,
        signing_root: None,
        signing_keys: Vec::new(),
    }
}

impl Transport for Fake {
    type Notices = NoNotices;

    async fn documents(&self) -> Result<Documents, TransportError> {
        self.ask(|state| {
            let me = state.project.updated_by;
            let summary = |document, of| DocumentSummary {
                document,
                version: version(of),
                space_id: None,
            };
            Documents {
                documents: vec![
                    summary(DocumentId::Profile(me), 1),
                    summary(DocumentId::Preferences(me), 1),
                    summary(DocumentId::Project(state.project.id), state.version),
                ],
                is_preparing: false,
                has_unreadable: false,
                is_unsettled: false,
            }
        })
    }

    async fn document(&self, id: DocumentId) -> Result<Document, TransportError> {
        self.ask(|state| {
            let (contents, of) = match id {
                DocumentId::Project(_) => {
                    let project = ProjectContents {
                        project: state.project.clone(),
                        members: Vec::new(),
                        task_lists: vec![state.list.clone()],
                        tags: Vec::new(),
                        tasks: Vec::new(),
                        recurrence_rules: Vec::new(),
                        task_tags: Vec::new(),
                        task_assignments: Vec::new(),
                        task_recurrences: Vec::new(),
                    };
                    (Contents::Project(Box::new(project)), state.version)
                }
                DocumentId::Profile(id) => (Contents::Profile(Box::new(user(id))), 1),
                DocumentId::Preferences(_) => {
                    let nothing = PreferencesContents {
                        tag_bookmarks: Vec::new(),
                        asked: Vec::new(),
                    };
                    (Contents::Preferences(nothing), 1)
                }
            };
            Document {
                version: version(of),
                contents,
            }
        })
    }

    async fn write(&self, request: &WriteRequest) -> Result<Written, TransportError> {
        self.ask(|state| {
            for write in &request.writes {
                let Edits::Project { edits, .. } = &write.edits else {
                    panic!("{write:?}");
                };
                for edit in edits {
                    match edit {
                        ProjectEdit::PutTask(task) if task.deleted => {
                            state.tasks.retain(|title| *title != task.title);
                        }
                        ProjectEdit::PutTask(task) if state.tasks.contains(&task.title) => {}
                        ProjectEdit::PutTask(task) => state.tasks.push(task.title.clone()),
                        other => panic!("{other:?}"),
                    }
                }
                state.version += 1;
            }
            Written {
                versions: vec![version(state.version); request.writes.len()],
            }
        })
    }

    async fn join_requests(&self) -> Result<JoinRequests, TransportError> {
        self.ask(|_| JoinRequests::default())
    }

    async fn decline(&self, _request: &JoinRequest) -> Result<(), TransportError> {
        self.ask(|_| ())
    }

    async fn ask_to_join(&self, _: &AskToJoin) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn withdraw(&self, _: ProjectId) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn leave(&self, _: ProjectId) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn settle(&self) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn web_access(&self) -> Result<WebAccess, TransportError> {
        Err(TransportError::NotFound)
    }

    async fn waiting_browsers(&self) -> Result<WaitingBrowsers, TransportError> {
        Err(TransportError::NotFound)
    }

    async fn approve_browser(&self, _: Uuid, _: &ApproveBrowser) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn logins(&self) -> Result<Logins, TransportError> {
        Err(TransportError::NotFound)
    }

    async fn end_login(&self, _: Uuid) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn sign_out(&self) -> Result<(), TransportError> {
        Err(TransportError::NotFound)
    }

    async fn notices(&self) -> Result<NoNotices, TransportError> {
        self.ask(|_| NoNotices)
    }
}

async fn until(what: &str, is_reached: impl Fn() -> bool) {
    for _ in 0..1000 {
        if is_reached() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never: {what}");
}

/// What someone does in the browser, with the server going away in between.
async fn use_the_page(page: Page, server: Fake, list: String) {
    let window = page.window();
    let state = window.global::<AppState>();
    let actions = window.global::<Actions>();
    let titles = || -> Vec<String> {
        let tasks = window.global::<AppState>().get_tasks();
        tasks.iter().map(|task| task.title.into()).collect()
    };
    let add = |title: &str| actions.invoke_add_task(list.as_str().into(), title.into());

    until("the data is shown", || {
        !state.get_loading() && state.get_projects().row_count() == 1
    })
    .await;
    assert!(window.global::<Capabilities>().get_server_storage());
    assert!(!page.is_unsafe_to_leave());

    add("Socks");
    until("the task is on the server", || server.tasks() == ["Socks"]).await;
    until("nothing is on its way", || !page.is_unsafe_to_leave()).await;
    assert_eq!(titles(), ["Socks"]);

    server.set_down(true);
    add("Hat");
    until("the page says that the server is gone", || {
        !state.get_server_connected() && state.get_has_unsent_changes()
    })
    .await;
    assert!(page.is_unsafe_to_leave());
    // What was changed before is kept, what comes after is not taken.
    add("Boots");
    until("the change is turned down", || state.get_has_error()).await;
    assert!(state.get_error_message().contains("no connection"));
    assert_eq!(titles(), ["Socks", "Hat"]);
    assert!(state.get_error_retryable());
    // Trying while nothing has changed ends the same, and offers the same.
    actions.invoke_retry_last_action();
    assert!(!state.get_has_error());
    until("it is turned down again", || state.get_has_error()).await;
    assert!(state.get_error_retryable());

    server.set_down(false);
    page.reconnect();
    until("the rest is sent", || server.tasks() == ["Socks", "Hat"]).await;
    until("the notice goes away", || {
        state.get_server_connected() && !state.get_has_unsent_changes()
    })
    .await;
    assert_eq!(titles(), ["Socks", "Hat"]);
    actions.invoke_retry_last_action();
    until("what was turned down is there", || {
        server.tasks() == ["Socks", "Hat", "Boots"] && titles() == ["Socks", "Hat", "Boots"]
    })
    .await;
    assert!(!state.get_has_error());

    // A deletion waits for the undo offer, but not when the page may close.
    let hat = state.get_tasks().row_data(1).unwrap();
    actions.invoke_delete_task(hat.id);
    assert!(state.get_undo_delete_visible());
    assert!(page.is_unsafe_to_leave());
    assert!(!state.get_undo_delete_visible());
    until("the task is gone", || server.tasks() == ["Socks", "Boots"]).await;
    until("nothing is on its way", || !page.is_unsafe_to_leave()).await;

    // An edit goes back to what it was, and forward again when retried.
    let is_packed = || state.get_tasks().row_data(0).unwrap().completed;
    let socks = state.get_tasks().row_data(0).unwrap();
    server.set_down(true);
    add("Map");
    until("the server is gone again", || !state.get_server_connected()).await;
    actions.invoke_toggle_task_completed(socks.id);
    assert!(is_packed());
    until("the edit is turned down", || state.get_has_error()).await;
    assert!(!is_packed());
    server.set_down(false);
    page.reconnect();
    until("the server is back", || {
        state.get_server_connected() && !state.get_has_unsent_changes()
    })
    .await;
    assert!(!is_packed());
    assert!(state.get_error_retryable());
    actions.invoke_retry_last_action();
    until("the edit is made after all", is_packed).await;
    assert!(!state.get_has_error());

    // Nothing to gain from asking the same again.
    actions.invoke_add_task("nowhere".into(), "Tent".into());
    until("an unknown list is an error", || state.get_has_error()).await;
    assert!(!state.get_error_retryable());

    let settings = window.global::<SettingsState>();
    assert_eq!(settings.get_server_url(), "https://example.com/");
    assert_eq!(settings.get_server_problem(), "");
}

#[test]
fn the_page_works_on_the_server_and_says_when_it_is_out_of_reach() {
    i_slint_backend_testing::init_integration_test_with_system_time();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();

    let me = UserId::new();
    let server = Fake::new(me);
    let list = server.0.lock().unwrap().list.id.to_string();
    let identity = WebIdentity {
        user_id: me,
        root: "ab".repeat(32),
        server_url: "https://example.com/".into(),
        email: "ann@example.com".into(),
    };
    let (repositories, link) = connect(identity, server.clone());
    runtime.block_on(link.load()).unwrap();
    // As in the browser, the link need not be able to change threads.
    std::thread::spawn({
        let runtime = runtime.handle().clone();
        move || runtime.block_on(link.run())
    });

    let page = Page::open(
        repositories,
        Arc::new(platform::Browser::default()),
        runtime.handle().clone().into(),
        "en-US",
    )
    .unwrap();
    let is_done = std::rc::Rc::new(std::cell::Cell::new(false));
    slint::spawn_local({
        let is_done = is_done.clone();
        async move {
            use_the_page(page, server, list).await;
            is_done.set(true);
            slint::quit_event_loop().unwrap();
        }
    })
    .unwrap();
    slint::run_event_loop_until_quit().unwrap();
    assert!(is_done.get());
}

/// Stands in for the browser's backend, which only builds for the browser.
mod platform {
    use std::path::{Path, PathBuf};

    use chrono::{DateTime, Utc};
    use flequit_platform::{
        AppPaths, Capabilities, Capability, FileFilter, FileHandle, FormFactor, NotificationId,
        NotificationRequest, PermissionState, Platform, PlatformError, PlatformResult,
    };

    pub struct Browser {
        capabilities: Capabilities,
        paths: AppPaths,
    }

    impl Default for Browser {
        fn default() -> Self {
            Self {
                capabilities: Capabilities::from_supported([Capability::ServerStorage]),
                paths: AppPaths::rooted_at(PathBuf::from("/nowhere")),
            }
        }
    }

    fn unsupported<T>() -> PlatformResult<T> {
        Err(PlatformError::Unsupported("in the browser"))
    }

    #[async_trait::async_trait]
    impl Platform for Browser {
        fn capabilities(&self) -> &Capabilities {
            &self.capabilities
        }

        fn form_factor(&self) -> FormFactor {
            FormFactor::Desktop
        }

        fn paths(&self) -> &AppPaths {
            &self.paths
        }

        async fn notification_permission(&self) -> PlatformResult<PermissionState> {
            Ok(PermissionState::Denied)
        }

        async fn request_notification_permission(&self) -> PlatformResult<PermissionState> {
            Ok(PermissionState::Denied)
        }

        async fn notify(&self, _: NotificationRequest) -> PlatformResult<NotificationId> {
            unsupported()
        }

        async fn schedule_notification(
            &self,
            _: NotificationRequest,
            _: DateTime<Utc>,
        ) -> PlatformResult<NotificationId> {
            unsupported()
        }

        async fn cancel_notification(&self, _: &NotificationId) -> PlatformResult<()> {
            unsupported()
        }

        async fn pick_file(&self, _: Option<FileFilter>) -> PlatformResult<Option<FileHandle>> {
            unsupported()
        }

        async fn save_file(&self, _: &str) -> PlatformResult<Option<FileHandle>> {
            unsupported()
        }

        async fn read_file(&self, _: &FileHandle) -> PlatformResult<Vec<u8>> {
            unsupported()
        }

        async fn write_file(&self, _: &FileHandle, _: &[u8]) -> PlatformResult<()> {
            unsupported()
        }

        fn open_url(&self, _: &str) -> PlatformResult<()> {
            unsupported()
        }

        fn open_path(&self, _: &Path) -> PlatformResult<()> {
            unsupported()
        }

        fn delete_permanently(&self, _: &Path) -> PlatformResult<()> {
            unsupported()
        }
    }
}
