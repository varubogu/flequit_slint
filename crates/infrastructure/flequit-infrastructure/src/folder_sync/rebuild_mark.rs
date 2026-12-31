//! SQLite の作り直しがまだ済んでいない文書の印（`{automerge}/rebuild/{文書}`）
//!
//! 取り込んだ後の作り直しは、書き込みが重なるとやめる。次の同期で新しい変更が無くてもやり直せるよう、
//! 作り直しが済むまで残す。
//!
//! 印には、取り込む前の文書の先頭（heads）を書く。SQLite にはそこまでの内容しか無いので、反映を諦めた変更を
//! SQLite の内容で直すとき（`automerge_sync::repair`）は、その時点との違いを書く。

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::signatures::ChangeHash;
use flequit_model::types::id_types::ProjectId;
use flequit_types::errors::repository_error::RepositoryError;

use super::{io, write_atomic};

/// 先頭を書いた印の 1 行目。以前の版の印は空のファイルだった
const BASE_HEADER: &str = "base";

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

    /// すでに印があれば、初めの先頭を残す
    pub(crate) fn set(&self, base: &[ChangeHash]) -> Result<(), RepositoryError> {
        if self.is_set() {
            return Ok(());
        }
        let mut text = format!("{BASE_HEADER}\n");
        for hash in base {
            text.push_str(&hex::encode(hash));
            text.push('\n');
        }
        write_atomic(&self.path, text.as_bytes())
    }

    /// 取り込む前の文書の先頭。以前の版が付けた印には無い
    pub(crate) fn base(&self) -> Option<Vec<ChangeHash>> {
        let text = fs::read_to_string(&self.path).ok()?;
        let mut lines = text.lines();
        if lines.next() != Some(BASE_HEADER) {
            return None;
        }
        lines
            .map(|line| hex::decode(line).ok()?.try_into().ok())
            .collect()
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
