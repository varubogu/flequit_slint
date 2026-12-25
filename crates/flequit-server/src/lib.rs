//! Flequit の同期サーバ
//!
//! - [`store`][]: 預かったデータの保存と、読み書きの可否の判定
//! - [`http`][]: API とログイン画面
//! - [`config`][]: 設定ファイル
//!
//! 今あるのはログイン、②の登録、端末の承認まで。荷をやり取りする API は次の段階で足す。
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`、`authentication.md`、`docs/ja/develop/design/api/api.md`

pub mod config;
pub mod http;
mod password;
mod secret;
pub mod store;
