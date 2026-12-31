//! SQLiteベースのローカルリポジトリ
//!
//! SQLiteデータベースを使用したローカルストレージの実装
//! 高速なクエリとリレーショナルなデータアクセスを提供

pub mod database_manager;
pub mod errors;
pub mod local_sqlite_repositories;
pub mod migrator;
pub mod models;
pub mod repositories;
// テスト支援は tests/support に移動（本番ビルドへ露出しない）

mod core_ports_impls;
