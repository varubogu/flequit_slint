//! Flequit の同期サーバ
//!
//! - [`store`][]: 預かったデータの保存と、読み書きの可否の判定
//! - [`http`][]: API とログイン画面
//! - [`documents`][]: 荷から組み立てた文書
//! - [`calendar`][]: 予定表の配信
//! - [`web`][]: ブラウザからの読み書き
//! - [`page_files`][]: ブラウザの画面のファイル
//! - [`providers`][]: 外部の ID プロバイダ
//! - [`passkeys`][]: パスキーの応答の確認
//! - [`config`][]: 設定ファイル
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`、`authentication.md`、`docs/ja/develop/design/api/api.md`

pub mod calendar;
pub mod config;
pub mod documents;
pub mod http;
pub mod page_files;
pub mod passkeys;
mod password;
pub mod providers;
mod secret;
pub mod store;
pub mod web;
