//! Flequit Repository Layer
//!
//! このクレートは、Flequitアプリケーションのリポジトリレイヤーを提供します。
//! ドメインロジックと具体的なストレージ実装の間のインターフェースを定義します。

pub mod error;
pub mod repositories;
pub mod transaction;
pub mod utils;

// 主要なリポジトリ型をre-export
pub use error::RepositoryError;
pub use repositories::*;
pub use transaction::TransactionManager;
