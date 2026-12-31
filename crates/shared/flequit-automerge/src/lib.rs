//! アプリと同期サーバが共有する、Automerge の文書
//!
//! 文書の中身の形（どのキーに何を置くか）、その読み書き、変更の署名と検証。文書はメモリの中のものだけを扱い、
//! ファイルに触れるのは署名の記録（[`signatures::SignatureLog`]）だけ。
//! 開いている文書の管理とファイルへの保存は `flequit-infrastructure-automerge` にある。
//!
//! 設計: `docs/ja/develop/design/data/automerge-structure.md`、
//! `docs/ja/develop/design/data/change-signatures.md`

pub mod collection;
mod document_type;
pub mod draft;
mod error;
pub mod json;
pub mod mirror;
pub mod preferences;
pub mod profile;
pub mod project;
pub mod server_spaces;
pub mod signatures;
pub mod signing_roots;

pub use document_type::DocumentType;
pub use error::ContentError;
