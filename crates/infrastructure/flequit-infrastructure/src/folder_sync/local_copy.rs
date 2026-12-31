//! パスで読み書きできない同期フォルダの、端末の中の写し
//!
//! モバイルで選んだフォルダは OS が解決する参照で、ファイルの一覧と、ファイルを丸ごと読み書きすることしか
//! できない（[`FolderStore`]）。そこで、フォルダと同じ形の写しを端末の中に置き、同期の処理は写しに対して行う。
//! 同期の初めに変わったファイルだけを写しへ取り込み（[`LocalCopy::pull`]）、書き出した自分のファイルのうち
//! 変わったものだけをフォルダへ送る（[`LocalCopy::push`]）。
//!
//! 写しは消えてもよい。次の同期で読み直し、送り直す。
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`「モバイル」

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use flequit_model::types::id_types::DeviceId;
use flequit_platform::{FolderStore, PlatformError};
use flequit_types::errors::repository_error::RepositoryError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::runtime::{Handle, RuntimeFlavor};

use super::{io, write_atomic};

/// フォルダの中の、Flequit の場所
const ROOT: &str = "flequit";
/// 写しと同じ場所に置く、読み書きの記録
const STATE_FILE: &str = "state.json";

fn unreachable_folder(error: PlatformError) -> RepositoryError {
    RepositoryError::IOError(format!("sync folder: {error}"))
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 時間のかかる読み書きの間、ほかの非同期の処理を別のスレッドへ移す
fn blocking<T>(work: impl FnOnce() -> T) -> T {
    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// 写しを置く場所と、フォルダを読み書きする口
#[derive(Clone)]
pub struct LocalCopies {
    store: Arc<dyn FolderStore>,
    dir: PathBuf,
    /// 写しと記録を、2 つの処理が同時に書かないようにする
    lock: Arc<Mutex<()>>,
}

impl std::fmt::Debug for LocalCopies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalCopies")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl LocalCopies {
    /// `dir` は消えてもよい場所
    pub fn new(store: Arc<dyn FolderStore>, dir: PathBuf) -> Self {
        Self {
            store,
            dir,
            lock: Arc::default(),
        }
    }

    /// `folder` の写し
    pub(crate) fn of(&self, folder: &Path) -> LocalCopy {
        let name = digest(folder.to_string_lossy().as_bytes());
        LocalCopy {
            copies: self.clone(),
            folder: folder.to_path_buf(),
            dir: self.dir.join(&name[..32]),
        }
    }
}

/// 前に見たときのファイル
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    size: Option<u64>,
    modified: Option<i64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    /// フォルダから取り込んだファイル
    received: BTreeMap<String, Stamp>,
    /// フォルダへ送ったファイルの、送った内容のハッシュ
    sent: BTreeMap<String, String>,
}

/// 1 つの同期フォルダの写し
#[derive(Debug)]
pub(crate) struct LocalCopy {
    copies: LocalCopies,
    folder: PathBuf,
    dir: PathBuf,
}

impl LocalCopy {
    /// 写し。選んだフォルダと同じ形をしている
    pub fn root(&self) -> PathBuf {
        self.dir.join("folder")
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.copies
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 読めない記録は無いものとして扱う。全部を読み直し、送り直すだけで済む
    fn state(&self) -> State {
        fs::read(self.dir.join(STATE_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, state: &State) -> Result<(), RepositoryError> {
        let bytes = serde_json::to_vec(state)
            .map_err(|e| RepositoryError::SerializationError(e.to_string()))?;
        write_atomic(&self.dir.join(STATE_FILE), &bytes)
    }

    /// フォルダにある変わったファイルを写しへ取り込み、消えたファイルを写しからも消す。
    /// 自分のディレクトリ（`me`）は取り込まない。戻り値はそこに今あるファイル
    pub fn pull(&self, me: &DeviceId) -> Result<HashSet<String>, RepositoryError> {
        blocking(|| {
            let _guard = self.lock();
            let mut state = self.state();
            let pulled = self.pull_into(&mut state, me);
            // 途中で失敗しても、読み終えたものは次に読まない
            self.save(&state)?;
            pulled
        })
    }

    fn pull_into(
        &self,
        state: &mut State,
        me: &DeviceId,
    ) -> Result<HashSet<String>, RepositoryError> {
        let store = &self.copies.store;
        let listed = store.list(&self.folder, ROOT).map_err(unreachable_folder)?;
        let mine = format!("{ROOT}/devices/{me}/");
        let root = self.root();
        let mut own = HashSet::new();
        let mut present = HashSet::new();
        for entry in listed {
            if entry.path.starts_with(&mine) {
                own.insert(entry.path);
                continue;
            }
            // 書きかけと、書いた端末だけが使うファイル
            if entry.path.ends_with(".tmp") || entry.path.ends_with(".heads") {
                continue;
            }
            present.insert(entry.path.clone());
            let stamp = Stamp {
                size: entry.size,
                modified: entry.modified,
            };
            let path = root.join(&entry.path);
            let is_known = stamp.size.is_some() && stamp.modified.is_some();
            if is_known && state.received.get(&entry.path) == Some(&stamp) && path.is_file() {
                continue;
            }
            // 1 つ読めなくても、ほかのファイルは受け取る。前の写しは残し、次の同期で読み直す
            match store.read(&self.folder, &entry.path) {
                Ok(Some(bytes)) => {
                    write_atomic(&path, &bytes)?;
                    state.received.insert(entry.path, stamp);
                }
                Ok(None) => {
                    present.remove(&entry.path);
                }
                Err(error) => {
                    tracing::warn!(%error, path = entry.path, "could not read a file in the sync folder");
                }
            }
        }
        let gone: Vec<String> = state
            .received
            .keys()
            .filter(|path| !present.contains(*path))
            .cloned()
            .collect();
        for path in gone {
            // 今の `me` のものになったディレクトリは、写しのほうが正しい
            if !path.starts_with(&mine) {
                remove_if_present(&root.join(&path))?;
            }
            state.received.remove(&path);
        }
        Ok(own)
    }

    /// 自分のディレクトリ（`me`）の、まだ送っていないファイルをフォルダへ送る。`present` は [`Self::pull`] の
    /// 戻り値で、フォルダから消えたファイルも送り直す
    pub fn push(&self, me: &DeviceId, present: &HashSet<String>) -> Result<(), RepositoryError> {
        blocking(|| {
            let _guard = self.lock();
            let mut state = self.state();
            let pushed = self.push_from(&mut state, me, present);
            self.save(&state)?;
            pushed
        })
    }

    fn push_from(
        &self,
        state: &mut State,
        me: &DeviceId,
        present: &HashSet<String>,
    ) -> Result<(), RepositoryError> {
        let mut files = Vec::new();
        list_files(&self.root(), &format!("{ROOT}/devices/{me}"), &mut files)?;
        // 書き出した時点の先頭は、文書と署名を送り終えてから（[`SentFiles`]）
        files.sort_by_key(|path| (path.ends_with(".heads"), path.clone()));
        for path in files {
            let bytes = fs::read(self.root().join(&path)).map_err(io)?;
            let hash = digest(&bytes);
            if present.contains(&path) && state.sent.get(&path) == Some(&hash) {
                continue;
            }
            self.copies
                .store
                .write(&self.folder, &path, &bytes)
                .map_err(unreachable_folder)?;
            state.sent.insert(path, hash);
        }
        Ok(())
    }

    /// フォルダへ送り終えたファイル
    pub fn sent_files(&self) -> SentFiles {
        let _guard = self.lock();
        SentFiles {
            root: self.root(),
            sent: self.state().sent,
        }
    }

    /// 写しに書いた `file` を、すぐにフォルダへ送る（依頼）
    pub fn write_through(&self, file: &Path) -> Result<(), RepositoryError> {
        let Some(path) = path_in_folder(&self.root(), file) else {
            return Ok(());
        };
        blocking(|| {
            let _guard = self.lock();
            let bytes = fs::read(file).map_err(io)?;
            // ほかの端末が消したら写しからも消えるよう、取り込んだものとして記録する
            let mut state = self.state();
            state.received.insert(
                path.clone(),
                Stamp {
                    size: None,
                    modified: None,
                },
            );
            self.save(&state)?;
            self.copies
                .store
                .write(&self.folder, &path, &bytes)
                .map_err(unreachable_folder)
        })
    }

    /// `file`（写しの中のパス）をフォルダから消す。写しからは呼び出し側が消す
    pub fn remove_through(&self, file: &Path) -> Result<(), RepositoryError> {
        let Some(path) = path_in_folder(&self.root(), file) else {
            return Ok(());
        };
        blocking(|| {
            let _guard = self.lock();
            self.copies
                .store
                .remove(&self.folder, &path)
                .map_err(unreachable_folder)
        })
    }
}

/// フォルダへ送り終えたファイルの、送った内容のハッシュ
#[derive(Debug)]
pub(crate) struct SentFiles {
    root: PathBuf,
    sent: BTreeMap<String, String>,
}

impl SentFiles {
    /// `file`（写しの中のパス）を、今の内容で送り終えているか
    pub fn has(&self, file: &Path) -> bool {
        path_in_folder(&self.root, file)
            .and_then(|path| self.sent.get(&path))
            .is_some_and(|hash| fs::read(file).is_ok_and(|bytes| digest(&bytes) == *hash))
    }
}

/// 写しの中のパスを、フォルダの中の `/` 区切りのパスにする
fn path_in_folder(root: &Path, file: &Path) -> Option<String> {
    let relative = file.strip_prefix(root).ok()?;
    let parts: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    Some(parts.join("/"))
}

fn remove_if_present(path: &Path) -> Result<(), RepositoryError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(io(error)),
        _ => Ok(()),
    }
}

/// `root` の中の `path` にあるファイルすべて（`root` からの `/` 区切りのパス）。書きかけは除く
fn list_files(root: &Path, path: &str, files: &mut Vec<String>) -> Result<(), RepositoryError> {
    let entries = match fs::read_dir(root.join(path)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io(error)),
    };
    for entry in entries {
        let entry = entry.map_err(io)?;
        let child = format!("{path}/{}", entry.file_name().to_string_lossy());
        if entry.path().is_dir() {
            list_files(root, &child, files)?;
        } else if !child.ends_with(".tmp") {
            files.push(child);
        }
    }
    Ok(())
}
