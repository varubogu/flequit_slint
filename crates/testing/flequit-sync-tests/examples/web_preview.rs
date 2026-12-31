//! ブラウザの画面を、本物のサーバにつないで動かす（開発用）
//!
//! ```sh
//! cargo run -p flequit-sync-tests --example web_preview
//! ```
//!
//! 使い捨てのサーバに 1 人を登録し、最初のプロジェクトを載せて、`web/` の画面を配る。ログインは本物で、新しい
//! ブラウザは、一緒に動いているアプリの代わりが自動で承認する。`--wait` を付けると承認せず、復旧鍵を表示する。
//! アカウントを新しく作れば、アプリを使わずに始めるところも見られる（パスキーが要る）。
//! **パスワードは決まっていて、だれでも登録できるので、手元だけで使う。**

#[path = "../tests/two_devices/support.rs"]
#[allow(dead_code)]
mod support;

use std::path::Path;
use std::time::Duration;

use flequit_core::facades::server_sync_facades::LoginOutcome;
use flequit_core::facades::web_access_facades as web_access;
use flequit_server::config::{LoginSettings, Registration};
use flequit_server::http;
use flequit_server::page_files::PageFiles;
use support::{ContentMode, Device, EMAIL, PASSWORD, Server};
use url::Url;

const ADDRESS: &str = "127.0.0.1:8080";

/// 待っているブラウザを承認し続ける
async fn approve_everyone(app: Device) {
    let repositories = &app.repositories;
    loop {
        let waiting = web_access::waiting_browsers(repositories, &app.store).await;
        for browser in waiting.unwrap() {
            let (id, code) = (&browser.id, &browser.confirmation_code);
            web_access::approve_browser(repositories, &app.store, id, code)
                .await
                .unwrap();
            println!("Approved {} ({code})", browser.name);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::main]
async fn main() {
    let waits = std::env::args().any(|argument| argument == "--wait");
    let listener = tokio::net::TcpListener::bind(ADDRESS)
        .await
        .expect("port 8080 is free");
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../web");
    let page = PageFiles::load(&folder).expect("web/ is complete");
    let server = Server::start(ContentMode::Readable).await;
    let app = Device::new("Preview").await;
    let outcome = app.log_in(&server, "register").await.unwrap();
    let LoginOutcome::Linked {
        new_keys: Some(keys),
    } = outcome
    else {
        panic!("the first login makes the keys");
    };
    let project = app.own_project().await.id;
    app.put_on_server(&project, true).await;
    app.sync().await;

    let url = Url::parse("http://localhost:8080/").unwrap();
    let login = LoginSettings::passwords(Registration::Open);
    let service = http::router(server.store.clone(), url.clone(), login, Some(page))
        .await
        .unwrap();
    println!("Flequit runs at {url}app/");
    println!("Log in as {EMAIL} with the password: {PASSWORD}");
    match waits {
        true => println!(
            "Browsers wait for approval. Recovery key: {}",
            keys.recovery_code
        ),
        false => {
            tokio::spawn(approve_everyone(app));
        }
    }
    axum::serve(listener, service).await.unwrap();
}
