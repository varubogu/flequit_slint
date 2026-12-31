//! Flequit Core Business Logic
//!
//! このクレートは、Flequitアプリケーションのコアビジネスロジックを提供します。
//! サービス、ファサード、型定義などを含みます。

pub mod error;
pub mod facades;
pub mod ports;
pub mod services;

pub use error::ServiceError;
// The UI shows these, but must not depend on flequit-repository.
pub use flequit_repository::RepositoryError;
pub use ports::infrastructure_repositories::InfrastructureRepositoriesTrait;
