//! プロジェクトの文書の形

pub mod collections;
mod contents;

pub use contents::{ProjectContents, ProjectRecords, project_fields, read_project};
