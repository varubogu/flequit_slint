//! アプリを使わずにブラウザだけで始めた人が、後からアプリを足すまでのテスト

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_core::facades::initialization_facades;
use flequit_core::facades::server_sync_facades::LoginOutcome;
use flequit_core::facades::web_access_facades::WebAccess;
use flequit_infrastructure_automerge::infrastructure::users::user::user_in;
use flequit_infrastructure_automerge::signatures::PublicKey;
use flequit_server::documents::Documents;
use flequit_server::store::{Identity, WaitingReason, recovery_message};
use flequit_web_api::ProjectEdit;
use serde_json::{Value, json};

use super::support::EMAIL;
use super::web::Browser;
use super::web_access::{LoggedIn, access};
use super::web_storage::{Page, running};
use super::*;

/// 復旧鍵だけを持つ人
pub struct Person {
    user: UserId,
    recovery: SecretKey,
}

impl Person {
    pub fn new() -> Self {
        Self {
            user: UserId::new(),
            recovery: SecretKey::generate(),
        }
    }

    pub fn principal(&self) -> Principal {
        Principal {
            user: self.user,
            root: self.recovery.public_key().key_id(),
        }
    }

    /// 画面に出る形の復旧鍵
    fn recovery_code(&self) -> String {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let bits: Vec<u8> = self
            .recovery
            .to_bytes()
            .iter()
            .flat_map(|byte| (0..8).rev().map(move |at| byte >> at & 1))
            .collect();
        bits.chunks(5)
            .map(|chunk| {
                let value = (0..5).fold(0, |value, at| {
                    value << 1 | chunk.get(at).copied().unwrap_or(0)
                });
                char::from(ALPHABET[usize::from(value)])
            })
            .collect()
    }

    /// 復旧鍵を持つ証拠と、サーバの鍵を認める項目
    fn answer(&self, server: &Server, page: &LoggedIn, challenge: &Value) -> (String, Value) {
        let fixed = |value: &Value| -> [u8; 32] {
            let bytes = hex::decode(value.as_str().unwrap()).unwrap();
            bytes.try_into().unwrap()
        };
        let session = page.session["session_id"].as_str().unwrap();
        let nonce = fixed(&challenge["nonce"]);
        let message = recovery_message(&server.url, session.parse().unwrap(), &nonce);
        let key = PublicKey::from_bytes(&fixed(&challenge["key"])).unwrap();
        let entry = KeyEntry::add(self.user, KeyRole::Server, key, &self.recovery);
        (
            URL_SAFE_NO_PAD.encode(self.recovery.sign(&message)),
            serde_json::from_str(&entry.to_json()).unwrap(),
        )
    }

    pub async fn start(&self, server: &Server, page: &LoggedIn, name: &str) {
        let challenge = page.post("v1/web/start/challenge", json!({})).await;
        let (signature, entry) = self.answer(server, page, &challenge);
        let root = KeyEntry::root(self.user, &self.recovery).to_json();
        let body = json!({
            "nonce": challenge["nonce"],
            "signature": signature,
            "display_name": name,
            "root": serde_json::from_str::<Value>(&root).unwrap(),
            "entry": entry,
        });
        let state = page.post("v1/web/start", body).await;
        assert_eq!(state["is_approved"], true);
    }

    async fn recover(&self, server: &Server, page: &LoggedIn) {
        let challenge = page.post("v1/web/recovery/challenge", json!({})).await;
        let (signature, entry) = self.answer(server, page, &challenge);
        let body = json!({
            "nonce": challenge["nonce"],
            "signature": signature,
            "entry": entry,
        });
        let state = page.post("v1/web/recovery", body).await;
        assert_eq!(state["is_approved"], true);
    }
}

/// 外部の ID プロバイダでも入れるアカウント。アプリのログインにはパスワードを使う
pub async fn account_with_provider(server: &Server) {
    let page = LoggedIn::through(server, "register").await;
    assert_eq!(page.session["can_start"], false, "a password is not enough");
    let account = server.store.login_account(EMAIL).await.unwrap().unwrap();
    let identity = Identity {
        issuer: "https://id.example".into(),
        subject: "ann".into(),
        label: "ann".into(),
    };
    server
        .store
        .add_identity(account.id, &identity)
        .await
        .unwrap();
}

/// ブラウザで最初のプロジェクトを作り、サーバに届くまで
async fn first_project(server: &Server, person: &Person) -> ProjectId {
    let (page, link) = Page::with(Browser::acting(server, person.principal())).await;
    let mut made = None;
    running(link, async {
        let web = &page.repositories;
        let trees = initialization_facades::load_all_project_trees(web)
            .await
            .unwrap();
        assert_eq!(trees.len(), 1, "there is something to start with");
        page.sent().await;
        made = Some(trees[0].id);
    })
    .await;
    // 開き直しても、増えない
    let (page, link) = Page::with(Browser::acting(server, person.principal())).await;
    running(link, async {
        let trees = initialization_facades::load_all_project_trees(&page.repositories)
            .await
            .unwrap();
        assert_eq!(trees.len(), 1);
        page.sent().await;
    })
    .await;
    made.unwrap()
}

/// ほかの人が受け取るプロフィールにある、鍵の一覧の項目の数
async fn keys_in_profile(server: &Server, person: &Person) -> usize {
    let spaces = server.store.visible_spaces(&person.principal()).await;
    let spaces = spaces.unwrap();
    let profile = spaces
        .iter()
        .find(|space| space.version.kind == DocumentKind::Profile)
        .unwrap();
    let user = person.user;
    Documents::new(server.store.clone())
        .read(profile.version.space, Duration::from_secs(10), move |doc| {
            Ok(user_in(doc, &user)?.unwrap().signing_keys.len())
        })
        .await
        .unwrap()
}

/// ブラウザで名前を変える
async fn rename_in_browser(server: &Server, person: &Person, id: ProjectId, name: &str) {
    let browser = Browser::acting(server, person.principal());
    let (seen, contents) = browser.project(id).await;
    let mut project = contents.project;
    project.name = name.into();
    let edit = ProjectEdit::PutProject(Box::new(project));
    browser.edit(id, &seen, vec![edit]).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn somebody_who_started_in_a_browser_adds_the_app() {
    let mut server = Server::start(ContentMode::Readable).await;
    account_with_provider(&server).await;
    let person = Person::new();
    let page = LoggedIn::new(&server).await;
    assert_eq!(page.session["can_start"], true);
    person.start(&server, &page, "Ann").await;
    assert_eq!(page.reads().await, 200);
    let project = first_project(&server, &person).await;

    // サーバの鍵が替わっても、復旧鍵で続けられる。端末が無いので、鍵の一覧はサーバがプロフィールに足す
    server.stop().await;
    server.store.renew_id().await.unwrap();
    server.resume().await;
    let page = LoggedIn::new(&server).await;
    assert_eq!(page.reads().await, 403);
    person.recover(&server, &page).await;
    assert_eq!(keys_in_profile(&server, &person).await, 3);
    rename_in_browser(&server, &person, project, "With the new key").await;

    // アプリでは、復旧鍵を入れて初めて読める
    let app = Device::new("App").await;
    let outcome = app.log_in(&server, "authorize").await.unwrap();
    assert!(!matches!(outcome, LoginOutcome::Linked { .. }));
    let approve = async |code: &str| {
        server_sync::approve_with_recovery(&app.repositories, &app.store, code).await
    };
    let other = Person::new().recovery_code();
    assert!(approve(&other).await.is_err());
    assert!(approve(&person.recovery_code()).await.unwrap());
    for _ in 0..2 {
        let report = app.sync().await.unwrap();
        assert_eq!(report.received.quarantined_changes, 0);
        assert_eq!(report.refused, None);
    }
    assert_eq!(app.user().await, person.user);
    assert_eq!(name_of(&app, &project).await, "With the new key");
    let users = &app.repositories.users;
    let me = users.find_by_id(&person.user).await.unwrap().unwrap();
    assert_eq!(me.display_name, "Ann");
    // アプリがあるので、もう「ブラウザだけ」ではない
    assert_eq!(access(&app).await, WebAccess::On);

    // どちらの変更も、もう一方へ届く
    app.rename(&project, "From the app").await;
    app.sync().await;
    let browser = Browser::acting(&server, person.principal());
    let (_, contents) = browser.project(project).await;
    assert_eq!(contents.project.name, "From the app");
    rename_in_browser(&server, &person, project, "From the browser").await;
    app.sync().await;
    assert_eq!(name_of(&app, &project).await, "From the browser");
}

/// 端末の無い人の置き場は、中身を読めない方式へ移せない。運営者には、ほかの理由と分けて見せる
#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_the_mode_waits_for_the_app() {
    let server = Server::start(ContentMode::Readable).await;
    let bob = registered(&server, "Bob", "bob@example.com").await;
    bob.sync().await;
    account_with_provider(&server).await;
    let person = Person::new();
    person
        .start(&server, &LoggedIn::new(&server).await, "Ann")
        .await;
    server
        .store
        .set_content_target(ContentMode::Sealed)
        .await
        .unwrap();
    let reasons = server.store.content_status().await.unwrap().reasons();
    assert_eq!(reasons.get(&WaitingReason::OwnerHasNoDevice), Some(&2));
    assert!(reasons.contains_key(&WaitingReason::WaitingForOwner));
}
