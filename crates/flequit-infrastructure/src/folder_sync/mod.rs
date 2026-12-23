//! 同期フォルダによる同期（#48 の最初の同期先）
//!
//! 各端末は `{同期フォルダ}/flequit/devices/{DeviceId}/` にだけ書き、他の端末のディレクトリを読む。
//! 取り込む変更は署名・鍵の一覧・作成者・役割で確かめ（`document_rules`）、満たさないものは隔離して
//! 次の取り込みで確かめ直す。取り込んだ文書の内容で SQLite を作り直す。
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`

mod quarantine;
mod rebuild;
mod requests;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use automerge::{Automerge, Change};
use flequit_infrastructure_automerge::infrastructure::document_manager::{
    DocumentManager, DocumentType,
};
use flequit_infrastructure_automerge::signatures::{
    KeyEntry, KeyId, KeyList, QuarantinedChange, SignatureLog, SigningState, document_rules,
    signatures_dir,
};
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{DeviceId, ProjectId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use tokio::sync::Mutex;

pub use quarantine::QuarantineEntry;
pub use rebuild::Rebuild;
pub use requests::{DeviceRequest, MemberRequestFile};

pub(crate) use quarantine::Quarantine;
pub(crate) use rebuild::Rebuilder;

/// 同期フォルダの中の Flequit の場所
#[derive(Debug, Clone)]
pub struct SyncFolder {
    root: PathBuf,
}

fn io(error: std::io::Error) -> RepositoryError {
    RepositoryError::IOError(error.to_string())
}

impl SyncFolder {
    pub fn new(folder: &Path) -> Self {
        Self {
            root: folder.join("flequit"),
        }
    }

    pub fn device_dir(&self, device_id: &DeviceId) -> PathBuf {
        self.root.join("devices").join(device_id.to_string())
    }

    pub fn requests_dir(&self) -> PathBuf {
        self.root.join("requests")
    }

    /// 自分以外の端末のディレクトリ
    pub fn peer_dirs(&self, me: &DeviceId) -> Result<Vec<PathBuf>, RepositoryError> {
        let dir = self.root.join("devices");
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io(error)),
        };
        let mut peers = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_dir() && name != me.to_string() {
                peers.push(entry.path());
            }
        }
        peers.sort();
        Ok(peers)
    }
}

/// 端末のディレクトリの中の、他の人のプロフィールの写しの置き場。自分の他の端末が、共有プロジェクトの
/// 変更を確かめるのに使う。参加の候補（[`users_in_folder`]）に混ざらないよう、自分のものとは分ける
pub(crate) fn members_dir(device_dir: &Path) -> PathBuf {
    device_dir.join("members")
}

/// 書きかけを読ませないよう、一時ファイルに書いてから名前を変える
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), RepositoryError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io)?;
    }
    let temp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|ext| ext.to_str()).unwrap_or("")
    ));
    fs::write(&temp, bytes).map_err(io)?;
    fs::rename(&temp, path).map_err(io)
}

/// 自分の文書の全体と署名の記録を、自分の端末のディレクトリへ書き出す
pub(crate) async fn export_document(
    documents: &Arc<Mutex<DocumentManager>>,
    signing: Option<&SigningState>,
    doc_type: &DocumentType,
    device_dir: &Path,
) -> Result<bool, RepositoryError> {
    let (bytes, heads, base) = {
        let mut manager = documents.lock().await;
        let document = manager.get_or_create(doc_type).await?;
        if document.heads().is_empty() {
            return Ok(false);
        }
        if let Some(signing) = signing {
            signing.ensure_adopted(&document);
        }
        (
            document.save_bytes(),
            document.heads(),
            manager.base_path().to_path_buf(),
        )
    };
    let filename = doc_type.filename();
    write_atomic(&device_dir.join(&filename), &bytes)?;
    // 書き出した時点の先頭。手元の先頭と比べて「未送信」を決める
    let heads_text: String = heads
        .iter()
        .map(|hash| format!("{}\n", hex::encode(hash)))
        .collect();
    write_atomic(&heads_file(device_dir, doc_type), heads_text.as_bytes())?;
    let local_signatures = signatures_dir(&base, &filename);
    let remote_signatures = signatures_dir(device_dir, &filename);
    for log in SignatureLog::list(&local_signatures)
        .map_err(|e| RepositoryError::IOError(e.to_string()))?
    {
        let text = fs::read(&log.path).map_err(io)?;
        let name = log.path.file_name().expect("a log file has a name");
        write_atomic(&remote_signatures.join(name), &text)?;
    }
    Ok(true)
}

/// 書き出した時点の先頭を書くファイル
pub(crate) fn heads_file(device_dir: &Path, doc_type: &DocumentType) -> PathBuf {
    let filename = doc_type.filename();
    let stem = filename.strip_suffix(".automerge").unwrap_or(&filename);
    device_dir.join(format!("{stem}.heads"))
}

/// 書き出した時点の先頭（まだ書き出していなければ `None`）
pub(crate) fn exported_heads(device_dir: &Path, doc_type: &DocumentType) -> Option<Vec<[u8; 32]>> {
    let text = fs::read_to_string(heads_file(device_dir, doc_type)).ok()?;
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| hex::decode(line).ok()?.try_into().ok())
        .collect()
}

/// 鍵の一覧の項目（JSON）を、起点 `root` から評価する。読めない項目は飛ばす
pub fn evaluate_key_list(user: UserId, root: &str, entries: &[String]) -> Option<KeyList> {
    let root = KeyId::from_hex(root).ok()?;
    let entries: Vec<KeyEntry> = entries
        .iter()
        .filter_map(|entry| KeyEntry::from_json(entry).ok())
        .collect();
    Some(KeyList::evaluate(user, root, &entries))
}

/// プロフィールの文書（バイト列）にある②
pub fn users_in_profile(bytes: &[u8]) -> Vec<User> {
    let Ok(doc) = Automerge::load(bytes) else {
        return Vec::new();
    };
    let root = flequit_infrastructure_automerge::infrastructure::json::read::read_map(
        &doc,
        &automerge::ROOT,
    );
    root.get("users")
        .and_then(|users| users.as_object())
        .map(|users| {
            users
                .values()
                .filter_map(|user| serde_json::from_value(user.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// 届いた文書に、隔離していた変更を足したもの（確かめ直すため）
fn with_quarantined(bytes: &[u8], quarantined: Vec<Vec<u8>>) -> Result<Vec<u8>, RepositoryError> {
    if quarantined.is_empty() {
        return Ok(bytes.to_vec());
    }
    let mut doc = Automerge::load(bytes)
        .map_err(|e| RepositoryError::AutomergeError(format!("incoming document: {e}")))?;
    let changes: Vec<Change> = quarantined
        .into_iter()
        .filter_map(|bytes| Change::from_bytes(bytes).ok())
        .collect();
    doc.apply_changes(changes)
        .map_err(|e| RepositoryError::AutomergeError(format!("quarantined changes: {e}")))?;
    Ok(doc.save())
}

/// 1 つの文書を、すべての相手の端末から取り込む
///
/// `key_lists` は取り込む前の手元の鍵の一覧。プロフィールの文書は、届いた中身の鍵の一覧の項目も
/// 手元の起点で評価して使う（承認が届いた直後の鍵を認めるため）。
pub(crate) async fn import_document(
    documents: &Arc<Mutex<DocumentManager>>,
    doc_type: &DocumentType,
    peers: &[PathBuf],
    key_lists: &[KeyList],
    roots: &HashMap<UserId, String>,
) -> Result<(usize, usize), RepositoryError> {
    let filename = doc_type.filename();
    let (document, base) = {
        let mut manager = documents.lock().await;
        (
            manager.get_or_create(doc_type).await?,
            manager.base_path().to_path_buf(),
        )
    };
    let quarantine = Quarantine::for_document(&base, &filename);
    let mut applied = 0;
    let mut quarantined: HashMap<[u8; 32], QuarantinedChange> = HashMap::new();
    let mut seen_any = false;
    for peer in peers {
        let path = peer.join(&filename);
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        seen_any = true;
        let combined = with_quarantined(&bytes, quarantine.changes()?)?;
        let mut lists = key_lists.to_vec();
        if let DocumentType::Profile(user_id) = doc_type {
            for user in users_in_profile(&combined) {
                if user.id == *user_id
                    && let Some(root) = roots.get(user_id)
                    && let Some(list) = evaluate_key_list(user.id, root, &user.signing_keys)
                {
                    lists.push(list);
                }
            }
        }
        let report = document
            .import_verified(
                &combined,
                &signatures_dir(peer, &filename),
                &lists,
                document_rules(doc_type),
            )
            .map_err(|e| RepositoryError::AutomergeError(e.to_string()))?;
        applied += report.applied.len();
        for change in report.quarantined {
            quarantined.insert(change.hash, change);
        }
    }
    if !seen_any {
        return Ok((0, 0));
    }
    // 別の相手から取り込めた変更は隔離から外す
    let present: HashSet<[u8; 32]> = document.changes_after(&[]).into_iter().collect();
    let remaining: Vec<QuarantinedChange> = quarantined
        .into_values()
        .filter(|change| !present.contains(&change.hash))
        .collect();
    quarantine.replace(&remaining)?;
    Ok((applied, remaining.len()))
}

/// 相手の端末のディレクトリにあるプロジェクトの文書
pub(crate) fn peer_projects(peers: &[PathBuf]) -> Result<HashSet<ProjectId>, RepositoryError> {
    let mut projects = HashSet::new();
    for peer in peers {
        for entry in fs::read_dir(peer).map_err(io)? {
            let name = entry
                .map_err(io)?
                .file_name()
                .to_string_lossy()
                .into_owned();
            if let Some(DocumentType::Project(id)) = DocumentType::from_filename(&name) {
                projects.insert(id);
            }
        }
    }
    Ok(projects)
}

/// 同期フォルダにある②（他の端末が書き出したプロフィール）
pub fn users_in_folder(folder: &SyncFolder, me: &DeviceId) -> Result<Vec<User>, RepositoryError> {
    let mut found: HashMap<UserId, User> = HashMap::new();
    for peer in folder.peer_dirs(me)? {
        for entry in fs::read_dir(&peer).map_err(io)? {
            let path = entry.map_err(io)?.path();
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if matches!(
                DocumentType::from_filename(&name),
                Some(DocumentType::Profile(_))
            ) && let Ok(bytes) = fs::read(&path)
            {
                for user in users_in_profile(&bytes) {
                    if user.signing_root.is_some() {
                        found.entry(user.id).or_insert(user);
                    }
                }
            }
        }
    }
    let mut users: Vec<User> = found.into_values().collect();
    users.sort_by(|a, b| a.display_name.cmp(&b.display_name));
    Ok(users)
}
