//! SQLite の作り直しがまだ済んでいない文書の印（`{automerge}/rebuild/{文書}`）
//!
//! 取り込んだ後の作り直しは、書き込みが重なるとやめる。次の同期で新しい変更が無くてもやり直せるよう、
//! 作り直しが済むまで残す。

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_model::types::id_types::ProjectId;
use flequit_types::errors::repository_error::RepositoryError;

use super::io;

pub(crate) struct RebuildMark {
    path: PathBuf,
}

fn root(automerge_dir: &Path) -> PathBuf {
    automerge_dir.join("rebuild")
}

impl RebuildMark {
    pub(crate) fn new(automerge_dir: &Path, doc_type: &DocumentType) -> Self {
        Self {
            path: root(automerge_dir).join(doc_type.filename()),
        }
    }

    pub(crate) fn set(&self) -> Result<(), RepositoryError> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(io)?;
        }
        fs::write(&self.path, []).map_err(io)
    }

    pub(crate) fn is_set(&self) -> bool {
        self.path.exists()
    }

    pub(crate) fn clear(&self) -> Result<(), RepositoryError> {
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(io(error)),
            _ => Ok(()),
        }
    }

    /// 作り直しが済んでいないプロジェクト
    pub(crate) fn projects(automerge_dir: &Path) -> Result<HashSet<ProjectId>, RepositoryError> {
        let entries = match fs::read_dir(root(automerge_dir)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(HashSet::new()),
            Err(error) => return Err(io(error)),
        };
        let mut projects = HashSet::new();
        for entry in entries {
            let name = entry.map_err(io)?.file_name();
            if let Some(DocumentType::Project(id)) =
                DocumentType::from_filename(&name.to_string_lossy())
            {
                projects.insert(id);
            }
        }
        Ok(projects)
    }
}
