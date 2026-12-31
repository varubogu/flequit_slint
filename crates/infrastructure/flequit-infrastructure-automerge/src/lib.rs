pub mod collection;
pub mod document;
pub mod document_manager;
pub mod errors;
pub mod file_storage;
pub mod local_automerge_repositories;
pub mod repositories;
pub mod server_spaces;
pub mod signing;
pub mod signing_roots;
mod verified_import;

// 公開API
pub use local_automerge_repositories::LocalAutomergeRepositories;
// テスト支援は tests/ 側でのみ使用（本番ビルドに露出しない）
