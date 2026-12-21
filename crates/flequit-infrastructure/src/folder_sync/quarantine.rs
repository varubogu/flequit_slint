//! 取り込まなかった変更の保管（`{automerge}/quarantine/{文書}/{ハッシュ}.change`）
//!
//! 次の取り込みで届いた変更と一緒に確かめ直す。鍵の一覧の更新が変更より遅れて届いたときに取り込める。

use std::fs;
use std::path::{Path, PathBuf};

use flequit_infrastructure_automerge::signatures::{QuarantineReason, QuarantinedChange};
use flequit_types::errors::repository_error::RepositoryError;

/// 1 つの文書の隔離した変更
pub(crate) struct Quarantine {
    dir: PathBuf,
}

/// 画面に出すための、隔離した変更の要約
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineEntry {
    /// 文書のファイル名（`project_{uuid}.automerge` 等）
    pub document: String,
    /// 変更のハッシュ（16 進）
    pub hash: String,
    /// `unsigned` / `rejected` / `missing_dependency`
    pub reason: String,
}

fn reason_name(reason: QuarantineReason) -> &'static str {
    match reason {
        QuarantineReason::Unsigned => "unsigned",
        QuarantineReason::Rejected => "rejected",
        QuarantineReason::MissingDependency => "missing_dependency",
    }
}

fn io(error: std::io::Error) -> RepositoryError {
    RepositoryError::IOError(error.to_string())
}

impl Quarantine {
    pub(crate) fn root(automerge_dir: &Path) -> PathBuf {
        automerge_dir.join("quarantine")
    }

    pub(crate) fn for_document(automerge_dir: &Path, document_filename: &str) -> Self {
        let stem = document_filename
            .strip_suffix(".automerge")
            .unwrap_or(document_filename);
        Self {
            dir: Self::root(automerge_dir).join(stem),
        }
    }

    /// 保管している変更の生のバイト列
    pub(crate) fn changes(&self) -> Result<Vec<Vec<u8>>, RepositoryError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io(error)),
        };
        let mut changes = Vec::new();
        for entry in entries {
            let path = entry.map_err(io)?.path();
            if path.extension().is_some_and(|ext| ext == "change") {
                changes.push(fs::read(&path).map_err(io)?);
            }
        }
        Ok(changes)
    }

    /// 今回の結果で置き換える: 取り込んだものは消え、残ったものと新しく隔離したものが残る
    pub(crate) fn replace(&self, quarantined: &[QuarantinedChange]) -> Result<(), RepositoryError> {
        if self.dir.exists() {
            fs::remove_dir_all(&self.dir).map_err(io)?;
        }
        if quarantined.is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&self.dir).map_err(io)?;
        for change in quarantined {
            let name = hex::encode(change.hash);
            fs::write(self.dir.join(format!("{name}.change")), &change.bytes).map_err(io)?;
            fs::write(
                self.dir.join(format!("{name}.reason")),
                reason_name(change.reason),
            )
            .map_err(io)?;
        }
        Ok(())
    }

    /// すべての文書の隔離した変更
    pub(crate) fn list_all(automerge_dir: &Path) -> Result<Vec<QuarantineEntry>, RepositoryError> {
        let root = Self::root(automerge_dir);
        let documents = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io(error)),
        };
        let mut found = Vec::new();
        for document in documents {
            let document = document.map_err(io)?;
            let name = document.file_name().to_string_lossy().into_owned();
            for entry in fs::read_dir(document.path()).map_err(io)? {
                let path = entry.map_err(io)?.path();
                if path.extension().is_some_and(|ext| ext == "reason") {
                    found.push(QuarantineEntry {
                        document: format!("{name}.automerge"),
                        hash: path
                            .file_stem()
                            .map(|stem| stem.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        reason: fs::read_to_string(&path).map_err(io)?.trim().to_string(),
                    });
                }
            }
        }
        found.sort_by(|a, b| (&a.document, &a.hash).cmp(&(&b.document, &b.hash)));
        Ok(found)
    }

    /// すべて破棄する
    pub(crate) fn discard_all(automerge_dir: &Path) -> Result<(), RepositoryError> {
        let root = Self::root(automerge_dir);
        if root.exists() {
            fs::remove_dir_all(root).map_err(io)?;
        }
        Ok(())
    }
}
