use super::file_storage::FileStorage;
use crate::{errors::automerge_error::AutomergeError, infrastructure::document::Document};
use automerge_repo::RepoHandle;
use chrono::{DateTime, Utc};
use flequit_model::types::id_types::{ProjectId, UserId};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// 削除されたドキュメントのメタデータ
/// .deleted/ フォルダに {filename}.meta.json として保存される
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletedDocumentMetadata {
    /// 削除されたドキュメントのタイプ
    pub doc_type: String,
    /// 削除日時（UTC）
    pub deleted_at: DateTime<Utc>,
    /// 元のファイル名
    pub original_filename: String,
    /// 元のファイルパス（base_pathからの相対パス）
    pub original_path: String,
}

/// Automerge ドキュメントの種類
///
/// 設計: `docs/ja/develop/design/data/automerge-repo-dataflow.md` §2
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DocumentType {
    /// 設定・プロジェクト一覧ドキュメント (settings.automerge)
    /// - プロジェクト一覧
    /// - アプリケーション設定
    /// - UI設定項目
    Settings,

    /// アカウント情報ドキュメント (account.automerge)
    /// - 認証情報
    /// - アカウント設定
    Account,

    /// ②（公開用ユーザーアカウント）のプロフィール (profile_{user_id}.automerge)
    ///
    /// 共有相手に見える。プロジェクトを共有する相手と同期する。後で鍵の一覧も入れる
    Profile(UserId),

    /// ②の個人設定 (preferences_{user_id}.automerge)
    ///
    /// ピン留めしたタグなど。その②の端末どうしでだけ同期し、共有相手には渡さない
    Preferences(UserId),

    /// 以前の、全員のプロフィールと個人設定を 1 つにまとめていた文書 (user.automerge)
    ///
    /// 起動時に [`DocumentType::Profile`] と [`DocumentType::Preferences`] へ移してから
    /// `.deleted/` へ移す。読むのはその移し替えだけ
    LegacyUser,

    /// プロジェクト別ドキュメント (project_{project_id}.automerge)
    /// - プロジェクト詳細
    /// - タスクリスト、タスク、サブタスク
    /// - タグ、メンバー
    Project(ProjectId), // project_id
}

const PROFILE_PREFIX: &str = "profile_";
const PREFERENCES_PREFIX: &str = "preferences_";

/// `{prefix}{uuid}.automerge` から `UserId` を取り出す
fn parse_user_id(filename: &str, prefix: &str) -> Option<UserId> {
    let id = filename.strip_prefix(prefix)?.strip_suffix(".automerge")?;
    UserId::try_from_str(id).ok()
}

impl DocumentType {
    /// ファイル名を生成
    pub fn filename(&self) -> String {
        match self {
            DocumentType::Settings => "settings.automerge".to_string(),
            DocumentType::Account => "account.automerge".to_string(),
            DocumentType::Profile(id) => format!("{PROFILE_PREFIX}{id}.automerge"),
            DocumentType::Preferences(id) => format!("{PREFERENCES_PREFIX}{id}.automerge"),
            DocumentType::LegacyUser => "user.automerge".to_string(),
            DocumentType::Project(id) => format!("project_{}.automerge", id),
        }
    }

    /// プロジェクトIDを取得（Project型の場合のみ）
    pub fn project_id(&self) -> Option<ProjectId> {
        match self {
            DocumentType::Project(id) => Some(*id),
            _ => None,
        }
    }

    /// ファイル名からDocumentTypeを判定
    pub fn from_filename(filename: &str) -> Option<Self> {
        match filename {
            "settings.automerge" => Some(DocumentType::Settings),
            "account.automerge" => Some(DocumentType::Account),
            "user.automerge" => Some(DocumentType::LegacyUser),
            name if name.starts_with(PROFILE_PREFIX) => {
                parse_user_id(name, PROFILE_PREFIX).map(DocumentType::Profile)
            }
            name if name.starts_with(PREFERENCES_PREFIX) => {
                parse_user_id(name, PREFERENCES_PREFIX).map(DocumentType::Preferences)
            }
            name if name.starts_with("project_") && name.ends_with(".automerge") => {
                // "project_{uuid}.automerge" から uuid を抽出
                let id_str = name.strip_prefix("project_")?.strip_suffix(".automerge")?;
                let uuid = uuid::Uuid::parse_str(id_str).ok()?;
                let project_id = ProjectId::from(uuid);
                Some(DocumentType::Project(project_id))
            }
            _ => None,
        }
    }
}

/// Automerge-Repo を止めるための操作口
///
/// [`DocumentManager`] はリポジトリ間で `Mutex` 越しに共有されるため、終了処理が
/// ロックを待たずに止められるよう、起動時に取り出して持っておく。
#[derive(Debug, Clone)]
pub struct RepoStopHandle {
    repo_handle: RepoHandle,
}

impl RepoStopHandle {
    /// 変更のあるドキュメントをファイルへ保存し終えるまで待ってから止める。
    ///
    /// Automerge-Repo は変更をバックグラウンドのスレッドで保存し、完了を通知しない。
    /// 止めるとそのスレッドが残りの保存を済ませてから終わるので、終了前に呼ぶと
    /// 直前の変更がファイルに残る。
    ///
    /// 止めた後にドキュメントへ書き込むと Automerge-Repo が panic するため、
    /// 書き込む処理がすべて終わってから呼ぶこと。保存は別スレッドで待ち、
    /// `timeout` を過ぎたら待つのをやめて `false` を返す（保存はそのスレッドで続く）。
    pub fn stop(self, timeout: std::time::Duration) -> bool {
        let (done, finished) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("automerge-repo-stop".to_string())
            .spawn(move || {
                if let Err(error) = self.repo_handle.stop() {
                    tracing::warn!(?error, "failed to stop the Automerge repo");
                }
                let _ = done.send(());
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "could not start a thread to stop the Automerge repo");
            return false;
        }
        finished.recv_timeout(timeout).is_ok()
    }
}

/// Automerge-Repoドキュメントの管理を行うマネージャー
#[derive(Debug)]
pub struct DocumentManager {
    base_path: PathBuf,
    repo_handle: RepoHandle,
    /// DocumentType -> Document のキャッシュ
    documents: HashMap<DocumentType, Document>,
    file_storage: std::sync::Arc<FileStorage>,
}

impl DocumentManager {
    /// 新しいDocumentManagerを作成
    pub fn new<P: AsRef<Path>>(base_path: P) -> Result<Self, AutomergeError> {
        let base_path = base_path.as_ref().to_path_buf();

        // ベースディレクトリを作成
        if !base_path.exists() {
            std::fs::create_dir_all(&base_path)
                .map_err(|e| AutomergeError::IOError(e.to_string()))?;
        }

        // FileStorageを使用してAutomerge-Repoを初期化
        let file_storage = std::sync::Arc::new(FileStorage::new(base_path.clone())?);
        let file_storage_clone = file_storage.clone();
        let repo = automerge_repo::Repo::new(None, Box::new((*file_storage_clone).clone()));
        let repo_handle = repo.run();

        tracing::info!("DocumentManager initialized without mapping files");

        Ok(Self {
            base_path,
            repo_handle,
            documents: HashMap::new(),
            file_storage,
        })
    }

    /// Automerge-Repo を止めるための操作口（アプリ終了時に使う）
    pub fn stop_handle(&self) -> RepoStopHandle {
        RepoStopHandle {
            repo_handle: self.repo_handle.clone(),
        }
    }

    /// ドキュメントファイルのフルパスを取得（将来の機能で使用予定）
    fn _document_path(&self, doc_type: &DocumentType) -> PathBuf {
        self.base_path.join(doc_type.filename())
    }

    /// ドキュメントを取得または作成
    pub async fn get_or_create(
        &mut self,
        doc_type: &DocumentType,
    ) -> Result<Document, AutomergeError> {
        tracing::debug!("get_or_create called for document type: {:?}", doc_type);

        // キャッシュから取得
        if let Some(doc) = self.documents.get(doc_type) {
            tracing::debug!("Document found in cache for type: {:?}", doc_type);
            return Ok(doc.clone());
        }

        // ファイルの存在確認
        let file_path = self.base_path.join(doc_type.filename());
        tracing::debug!("Checking if file exists: {:?}", file_path);
        let doc_handle = if file_path.exists() {
            // 既存ファイルをロード
            tracing::info!("Loading existing document from file: {:?}", file_path);
            let doc_id = self
                .file_storage
                .get_document_id_by_filename(&doc_type.filename())?;
            tracing::debug!(
                "Retrieved DocumentId {} for filename {}",
                doc_id,
                doc_type.filename()
            );
            self.repo_handle
                .request_document(doc_id)
                .await
                .map_err(|e| {
                    tracing::error!("Failed to load document from {:?}: {:?}", file_path, e);
                    AutomergeError::AutomergeError(format!(
                        "Failed to load document from {:?}: {:?}",
                        file_path, e
                    ))
                })?
        } else {
            // 新しいドキュメントを作成
            tracing::info!(
                "Creating new document for {:?} at {:?}",
                doc_type,
                file_path
            );
            let handle = self.repo_handle.new_document();
            let doc_id = handle.document_id();

            // ファイル名をDocumentIdに紐付け（メモリ内のみ）
            let desired_filename = doc_type.filename().replace(".automerge", "");
            self.file_storage
                .set_mapping(doc_id.clone(), desired_filename.clone());
            tracing::info!(
                "Mapped filename '{}' to document ID {} (in memory)",
                desired_filename,
                doc_id
            );

            handle
        };

        let doc = Document::new(self.base_path.clone(), doc_type.clone(), doc_handle);
        self.documents.insert(doc_type.clone(), doc.clone());
        Ok(doc)
    }

    /// ドキュメントからデータをロード
    pub async fn load_document<T: serde::de::DeserializeOwned + serde::Serialize>(
        &mut self,
        doc_type: &DocumentType,
    ) -> Result<Option<T>, AutomergeError> {
        let doc = self.get_or_create(doc_type).await?;
        doc.load_data("root").await
    }

    /// ドキュメントにデータを保存
    pub async fn save_document<T: serde::Serialize>(
        &mut self,
        doc_type: &DocumentType,
        data: &T,
    ) -> Result<(), AutomergeError> {
        let doc = self.get_or_create(doc_type).await?;
        doc.save_data("root", data).await
    }

    /// ドキュメントから指定されたキーのデータを読み込み
    pub async fn load_data<T: serde::de::DeserializeOwned + serde::Serialize>(
        &mut self,
        doc_type: &DocumentType,
        key: &str,
    ) -> Result<Option<T>, AutomergeError> {
        let doc = self.get_or_create(doc_type).await?;
        doc.load_data(key).await
    }

    /// ドキュメントに指定されたキーでデータを保存
    pub async fn save_data<T: serde::Serialize>(
        &mut self,
        doc_type: &DocumentType,
        key: &str,
        data: &T,
    ) -> Result<(), AutomergeError> {
        let doc = self.get_or_create(doc_type).await?;
        doc.save_data(key, data).await
    }

    /// ネストしたパスでデータを保存
    ///
    /// パスの先の値だけを差分で書く。途中のパスが無ければ Map を作る。
    pub async fn save_data_at_nested_path<T: serde::Serialize>(
        &mut self,
        doc_type: &DocumentType,
        path: &[&str],
        data: &T,
    ) -> Result<(), AutomergeError> {
        if path.is_empty() {
            return Err(AutomergeError::InvalidPath(
                "Empty path provided".to_string(),
            ));
        }

        let doc = self.get_or_create(doc_type).await?;
        doc.save_data_at_path(path, data).await
    }

    /// ネストしたパスの値を消す。消す値があったかどうかを返す
    pub async fn delete_data_at_nested_path(
        &mut self,
        doc_type: &DocumentType,
        path: &[&str],
    ) -> Result<bool, AutomergeError> {
        if path.is_empty() {
            return Err(AutomergeError::InvalidPath(
                "Empty path provided".to_string(),
            ));
        }

        let doc = self.get_or_create(doc_type).await?;
        doc.delete_data_at_path(path).await
    }

    /// ネストしたパスからデータを読み込み
    pub async fn load_data_at_nested_path<T: serde::de::DeserializeOwned + serde::Serialize>(
        &mut self,
        doc_type: &DocumentType,
        path: &[&str],
    ) -> Result<Option<T>, AutomergeError> {
        if path.is_empty() {
            return Err(AutomergeError::InvalidPath(
                "Empty path provided".to_string(),
            ));
        }

        let doc = self.get_or_create(doc_type).await?;

        // まず基本キー（パスの最初の要素）でデータを取得
        let base_key = path[0];
        let base_data: Option<serde_json::Value> = doc.load_data(base_key).await?;

        // データが存在しない場合はNoneを返す
        let mut current = match base_data {
            Some(data) => data,
            None => return Ok(None),
        };

        // ネストしたパスを辿る
        for &segment in &path[1..] {
            current = match current.get(segment) {
                Some(value) => value.clone(),
                None => return Ok(None), // パスが存在しない場合はNone
            };
        }

        // 最終的な値をデシリアライズ
        serde_json::from_value(current)
            .map(Some)
            .map_err(|e| AutomergeError::SerializationError(e.to_string()))
    }

    /// ドキュメントを削除（.deletedフォルダに移動）
    ///
    /// 削除されたファイルは .deleted/ サブフォルダに移動され、
    /// アプリケーションから復元または完全削除（ゴミ箱移動）が可能です。
    ///
    /// Automerge-Repo の保存待ちの変更がファイルを作り直さないよう、
    /// このドキュメントへの書き込みを止めてからファイルを動かす。
    pub fn delete(&mut self, doc_type: DocumentType) -> Result<(), AutomergeError> {
        // メモリ内のドキュメントを削除
        let cached_id = self
            .documents
            .remove(&doc_type)
            .map(|doc| doc.handle.document_id());
        let mapped_id = self
            .file_storage
            .find_document_id_by_filename(&doc_type.filename());

        self.file_storage
            .retire_documents(cached_id.into_iter().chain(mapped_id), || {
                self.move_to_deleted(&doc_type)
            })
    }

    /// ドキュメントのファイルを .deleted/ フォルダへ移し、メタデータを書く
    fn move_to_deleted(&self, doc_type: &DocumentType) -> Result<(), AutomergeError> {
        let source_path = self.base_path.join(doc_type.filename());
        if !source_path.exists() {
            return Ok(()); // ファイルが存在しなければ何もしない
        }

        // .deleted/ フォルダを作成
        let deleted_dir = self.base_path.join(".deleted");
        std::fs::create_dir_all(&deleted_dir).map_err(|e| {
            AutomergeError::IOError(format!("Failed to create .deleted directory: {}", e))
        })?;

        // ファイルを .deleted/ フォルダに移動
        let dest_path = deleted_dir.join(doc_type.filename());
        std::fs::rename(&source_path, &dest_path).map_err(|e| {
            AutomergeError::IOError(format!("Failed to move file to .deleted: {}", e))
        })?;

        // メタデータファイルを作成
        let metadata = DeletedDocumentMetadata {
            doc_type: format!("{:?}", doc_type),
            deleted_at: Utc::now(),
            original_filename: doc_type.filename(),
            original_path: source_path.to_string_lossy().to_string(),
        };

        let meta_filename = format!(
            "{}.meta.json",
            doc_type.filename().replace(".automerge", "")
        );
        let meta_path = deleted_dir.join(meta_filename);
        let meta_json = serde_json::to_string_pretty(&metadata)
            .map_err(|e| AutomergeError::SerializationError(e.to_string()))?;
        std::fs::write(&meta_path, meta_json).map_err(|e| {
            AutomergeError::IOError(format!("Failed to write metadata file: {}", e))
        })?;

        tracing::info!(
            "Moved to .deleted folder: {:?} -> {:?} (with metadata)",
            source_path,
            dest_path
        );

        Ok(())
    }

    /// 既存のドキュメントが存在するかチェック
    pub fn exists(&self, doc_type: &DocumentType) -> bool {
        self.documents.contains_key(doc_type)
    }

    /// 文書のファイルを置くディレクトリ
    pub fn base_path(&self) -> &Path {
        &self.base_path
    }

    /// プロフィールの文書がある②の一覧（ファイルと、まだ保存されていない作成済みの文書）
    pub fn list_profile_user_ids(&self) -> Result<Vec<UserId>, AutomergeError> {
        let mut ids: Vec<UserId> = self
            .documents
            .keys()
            .filter_map(|doc_type| match doc_type {
                DocumentType::Profile(id) => Some(*id),
                _ => None,
            })
            .collect();
        let entries = std::fs::read_dir(&self.base_path)
            .map_err(|e| AutomergeError::IOError(e.to_string()))?;
        for entry in entries {
            let entry = entry.map_err(|e| AutomergeError::IOError(e.to_string()))?;
            if let Some(DocumentType::Profile(id)) =
                DocumentType::from_filename(&entry.file_name().to_string_lossy())
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// 以前の `user.automerge` がまだ残っているか
    pub fn has_legacy_user_document(&self) -> bool {
        self.base_path
            .join(DocumentType::LegacyUser.filename())
            .exists()
    }

    /// 全ドキュメントタイプのリストを取得
    pub fn list_document_types(&self) -> Result<Vec<DocumentType>, AutomergeError> {
        Ok(self.documents.keys().cloned().collect())
    }

    /// メモリ内のドキュメントをクリア
    pub fn clear_cache(&mut self) -> Result<(), AutomergeError> {
        self.documents.clear();
        Ok(())
    }

    /// 全てのドキュメントをJSONファイルに出力
    pub async fn export_all_documents_to_directory<P: AsRef<Path>>(
        &mut self,
        output_dir: P,
        description: Option<&str>,
    ) -> Result<(), AutomergeError> {
        let output_dir = output_dir.as_ref();

        // 出力ディレクトリを作成
        if !output_dir.exists() {
            std::fs::create_dir_all(output_dir)
                .map_err(|e| AutomergeError::IOError(e.to_string()))?;
        }

        let document_types = self.list_document_types()?;
        let total_documents = document_types.len();

        for doc_type in &document_types {
            let filename = format!("{}.json", doc_type.filename().replace(".automerge", ""));
            let output_path = output_dir.join(filename);
            if let Some(doc) = self.documents.get(doc_type) {
                doc.export_json(output_path, description).await?;
            }
        }

        // サマリーファイルを作成
        let summary = serde_json::json!({
            "export_metadata": {
                "exported_at": chrono::Utc::now().to_rfc3339(),
                "description": description.unwrap_or("Batch document export"),
                "total_documents": total_documents
            },
            "documents": document_types.iter().map(|dt| {
                serde_json::json!({
                    "type": format!("{:?}", dt),
                    "filename": dt.filename(),
                    "json_file": format!("{}.json", dt.filename().replace(".automerge", ""))
                })
            }).collect::<Vec<_>>()
        });

        let summary_path = output_dir.join("export_summary.json");
        let summary_string = serde_json::to_string_pretty(&summary)
            .map_err(|e| AutomergeError::SerializationError(e.to_string()))?;

        std::fs::write(summary_path, summary_string)
            .map_err(|e| AutomergeError::IOError(e.to_string()))?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_document_manager() {
        let temp_dir = TempDir::new().unwrap();
        let mut manager = DocumentManager::new(temp_dir.path()).unwrap();

        // 基本的なドキュメント作成テスト
        let doc_type = DocumentType::Settings;
        let _doc_handle = manager.get_or_create(&doc_type).await.unwrap();

        // ドキュメントが作成されたことを確認
        assert!(manager.exists(&doc_type));
    }

    #[tokio::test]
    async fn test_save_and_load_simple_data() {
        let temp_dir = TempDir::new().unwrap();
        let mut manager = DocumentManager::new(temp_dir.path()).unwrap();

        let doc_type = DocumentType::Settings;
        let test_key = "test_key";
        let test_value = "test_value";
        let doc = manager.get_or_create(&doc_type).await.ok().unwrap();

        // データを保存
        doc.save_data(test_key, &test_value).await.unwrap();

        // データを読み込み
        let loaded_value: Option<String> = doc.load_data(test_key).await.unwrap();
        assert_eq!(loaded_value, Some(test_value.to_string()));
    }

    #[tokio::test]
    async fn test_save_and_load_nested_object() {
        let temp_dir = TempDir::new().unwrap();
        let mut manager = DocumentManager::new(temp_dir.path()).unwrap();

        let doc_type = DocumentType::Settings;

        let test_key = "user_config";
        // ネストしたオブジェクトを作成
        let test_data = json!({
            "user": {
                "name": "テストユーザー",
                "age": 30,
                "preferences": {
                    "theme": "dark",
                    "language": "ja"
                }
            },
            "settings": {
                "notifications": true,
                "auto_save": false
            }
        });

        let doc = manager.get_or_create(&doc_type).await.ok().unwrap();

        // データを保存
        doc.save_data(test_key, &test_data).await.unwrap();

        // データを読み込み
        let loaded_data: Option<serde_json::Value> = doc.load_data(test_key).await.unwrap();

        assert!(loaded_data.is_some());
        let loaded = loaded_data.unwrap();

        // ネストしたデータが正しく読み込まれることを確認
        assert_eq!(loaded["user"]["name"], "テストユーザー");
        assert_eq!(loaded["user"]["age"], 30);
        assert_eq!(loaded["user"]["preferences"]["theme"], "dark");
        assert_eq!(loaded["user"]["preferences"]["language"], "ja");
        assert_eq!(loaded["settings"]["notifications"], true);
        assert_eq!(loaded["settings"]["auto_save"], false);
    }

    #[tokio::test]
    async fn test_save_and_load_array() {
        let temp_dir = TempDir::new().unwrap();
        let mut manager = DocumentManager::new(temp_dir.path()).unwrap();

        let doc_type = DocumentType::Settings;

        let doc = manager.get_or_create(&doc_type).await.ok().unwrap();

        // 配列データを作成
        let test_array = json!([
            {"id": 1, "name": "項目1"},
            {"id": 2, "name": "項目2"},
            {"id": 3, "name": "項目3"}
        ]);

        // データを保存
        doc.save_data("items", &test_array).await.unwrap();

        // データを読み込み
        let loaded_array: Option<serde_json::Value> = doc.load_data("items").await.unwrap();

        assert!(loaded_array.is_some());
        let loaded = loaded_array.unwrap();

        // 配列データが正しく読み込まれることを確認
        assert!(loaded.is_array());
        let arr = loaded.as_array().unwrap();
        assert_eq!(arr.len(), 3);
        assert_eq!(arr[0]["id"], 1);
        assert_eq!(arr[0]["name"], "項目1");
        assert_eq!(arr[1]["id"], 2);
        assert_eq!(arr[1]["name"], "項目2");
        assert_eq!(arr[2]["id"], 3);
        assert_eq!(arr[2]["name"], "項目3");
    }

    #[tokio::test]
    async fn test_load_nonexistent_data() {
        let temp_dir = TempDir::new().unwrap();
        let mut manager = DocumentManager::new(temp_dir.path()).unwrap();

        let doc_type = DocumentType::Settings;
        let doc = manager.get_or_create(&doc_type).await.ok().unwrap();

        // 存在しないキーを読み込み
        let loaded_value: Option<String> = doc.load_data("nonexistent_key").await.unwrap();
        assert_eq!(loaded_value, None);
    }

    /// 保存した直後に消しても、保存待ちの変更がファイルを作り直さない
    #[tokio::test]
    async fn deleting_right_after_a_save_leaves_no_file_behind() {
        let temp_dir = TempDir::new().unwrap();
        let mut manager = DocumentManager::new(temp_dir.path()).unwrap();
        let doc_type = DocumentType::Project(ProjectId::new());
        let path = temp_dir.path().join(doc_type.filename());

        let doc = manager.get_or_create(&doc_type).await.unwrap();
        doc.save_data("name", &"first").await.unwrap();
        doc.save_data("name", &"second").await.unwrap();
        manager.delete(doc_type).unwrap();

        // 止めると保存待ちの変更を書き終えてから終わる
        assert!(
            manager
                .stop_handle()
                .stop(std::time::Duration::from_secs(10))
        );
        assert!(!path.exists(), "deleted document was written again");
    }
}
