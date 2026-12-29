//! ブラウザの保存
//!
//! アプリの `flequit-infrastructure` の代わりに、core の求める保存の口を、メモリと同期サーバへの要求で満たす。
//! ブラウザの保存領域（`localStorage`・IndexedDB 等）には何も置かない。
//!
//! - リポジトリ（[`WebRepositories`]）はメモリだけを読み書きし、待つことがない
//! - 通信は [`Link`] だけが行う。ブラウザの通信は別のスレッドへ渡せず（`Send` でない）、core の口は渡せることを
//!   求めるため、分けてある
//! - サーバとのやりとりは [`Transport`] で差し替えられる。ブラウザでは `BrowserTransport`（feature `wasm`）
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「読み書き」

#[cfg(feature = "wasm")]
mod browser;
#[cfg(any(test, feature = "wasm"))]
mod http;
mod link;
mod memory;
mod outbox;
mod repositories;
mod state;
#[cfg(test)]
mod tests;
mod token;
mod transport;

#[cfg(feature = "wasm")]
pub use browser::{BrowserTransport, Login};
pub use link::Link;
pub use repositories::WebRepositories;
pub use state::Status;
pub use token::AccessToken;
pub use transport::{Transport, TransportError, TransportNotices};

use std::sync::Arc;

use flequit_model::types::id_types::UserId;

/// ログインして分かる、使う人とサーバ
#[derive(Debug, Clone)]
pub struct WebIdentity {
    pub user_id: UserId,
    /// 指紋の起点（16 進）
    pub root: String,
    pub server_url: String,
    pub email: String,
}

/// 保存を作る。[`Link::load`] で中身を受け取ってから画面を始め、[`Link::run`] を動かし続ける
pub fn connect<T: Transport>(identity: WebIdentity, transport: T) -> (WebRepositories, Link<T>) {
    let shared = Arc::new(state::Shared::new(identity));
    let (line, inbox) = link::line();
    (
        WebRepositories::new(shared.clone(), line),
        Link::new(shared, inbox, transport),
    )
}
