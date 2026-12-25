//! Flequit の同期サーバ
//!
//! - [`store`][]: 預かったデータの保存と、読み書きの可否の判定
//! - [`http`][]: API とログイン画面
//! - [`config`][]: 設定ファイル
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`、`authentication.md`、`docs/ja/develop/design/api/api.md`

pub mod config;
pub mod http;
mod password;
mod secret;
pub mod store;
