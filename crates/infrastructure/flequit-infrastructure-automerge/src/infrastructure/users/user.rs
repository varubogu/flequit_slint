use crate::errors::automerge_error::AutomergeError;
use crate::infrastructure::collection::{Collection, read_collection};

use super::super::document_manager::{DocumentManager, DocumentType};
use super::legacy::migrate_legacy_user_document;
use async_trait::async_trait;
use automerge::Automerge;
use chrono::{DateTime, Utc};
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::UserId;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_repository::repositories::users::user_repository_trait::UserRepositoryTrait;
use flequit_types::errors::repository_error::RepositoryError;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// プロフィールの文書の中身。1 つの文書には、その②の 1 件だけが入る
pub(crate) const USERS: Collection<User> = Collection::new("users", |user| user.id.to_string());

/// ②（公開用ユーザーアカウント）のプロフィール
///
/// ②ごとに `profile_{user_id}.automerge` を 1 つ持つ。共有相手と同期するのはこの文書だけで、
/// 個人設定（`preferences_{user_id}.automerge`）は含めない。
/// 設計: `docs/ja/develop/design/data/automerge-repo-dataflow.md` §2
#[derive(Debug)]
pub struct UserLocalAutomergeRepository {
    document_manager: Arc<Mutex<DocumentManager>>,
}

impl UserLocalAutomergeRepository {
    pub async fn new(base_path: PathBuf) -> Result<Self, RepositoryError> {
        let document_manager = DocumentManager::new(base_path)?;
        Self::new_with_manager(Arc::new(Mutex::new(document_manager))).await
    }

    /// 以前の `user.automerge` が残っていれば、先に②ごとの文書へ移す
    pub async fn new_with_manager(
        document_manager: Arc<Mutex<DocumentManager>>,
    ) -> Result<Self, RepositoryError> {
        {
            let mut manager = document_manager.lock().await;
            migrate_legacy_user_document(&mut manager).await?;
        }
        Ok(Self { document_manager })
    }

    async fn has_profile(&self, user_id: &UserId) -> Result<bool, RepositoryError> {
        let manager = self.document_manager.lock().await;
        Ok(manager.list_profile_user_ids()?.contains(user_id))
    }

    pub async fn list_users(&self) -> Result<Vec<User>, RepositoryError> {
        let mut manager = self.document_manager.lock().await;
        let mut users = Vec::new();
        for id in manager.list_profile_user_ids()? {
            let document = manager.get_or_create(&DocumentType::Profile(id)).await?;
            if let Some(user) = document.load_entry(&USERS, &id.to_string()).await? {
                users.push(user);
            }
        }
        Ok(users)
    }

    pub async fn get_user(&self, user_id: &str) -> Result<Option<User>, RepositoryError> {
        let Ok(id) = UserId::try_from_str(user_id) else {
            return Ok(None);
        };
        // 読むだけで空の文書を作らない
        if !self.has_profile(&id).await? {
            return Ok(None);
        }
        let mut manager = self.document_manager.lock().await;
        let document = manager.get_or_create(&DocumentType::Profile(id)).await?;
        Ok(document.load_entry(&USERS, user_id).await?)
    }

    pub async fn set_user(&self, user: &User) -> Result<(), RepositoryError> {
        let mut manager = self.document_manager.lock().await;
        let document = manager
            .get_or_create(&DocumentType::Profile(user.id))
            .await?;
        Ok(document.put_entry(&USERS, user).await?)
    }

    pub async fn delete_user(&self, user_id: &str) -> Result<bool, RepositoryError> {
        let Ok(id) = UserId::try_from_str(user_id) else {
            return Ok(false);
        };
        if !self.has_profile(&id).await? {
            return Ok(false);
        }
        let mut manager = self.document_manager.lock().await;
        let document = manager.get_or_create(&DocumentType::Profile(id)).await?;
        Ok(document.delete_entry(&USERS, user_id).await?)
    }

    pub async fn find_by_email(&self, email: &str) -> Result<Option<User>, RepositoryError> {
        let users = self.list_users().await?;
        Ok(users
            .into_iter()
            .find(|user| user.email.as_deref() == Some(email)))
    }

    pub async fn find_by_username(&self, username: &str) -> Result<Option<User>, RepositoryError> {
        let users = self.list_users().await?;
        Ok(users.into_iter().find(|user| user.handle_id == username))
    }

    pub async fn find_by_name_partial(&self, name: &str) -> Result<Vec<User>, RepositoryError> {
        let users = self.list_users().await?;
        Ok(users
            .into_iter()
            .filter(|user| user.handle_id.contains(name))
            .collect())
    }

    pub async fn find_by_display_name_partial(
        &self,
        display_name: &str,
    ) -> Result<Vec<User>, RepositoryError> {
        let users = self.list_users().await?;
        Ok(users
            .into_iter()
            .filter(|user| user.display_name.contains(display_name))
            .collect())
    }
}

// Repository<User, UserId> トレイトの実装
impl UserRepositoryTrait for UserLocalAutomergeRepository {}

#[async_trait]
impl Repository<User, UserId> for UserLocalAutomergeRepository {
    async fn save(
        &self,
        entity: &User,
        _user_id: &UserId,
        _timestamp: &DateTime<Utc>,
    ) -> Result<(), RepositoryError> {
        // 既存のset_userメソッドを活用
        self.set_user(entity).await
    }

    async fn find_by_id(&self, id: &UserId) -> Result<Option<User>, RepositoryError> {
        // 既存のget_userメソッドを活用
        self.get_user(&id.to_string()).await
    }

    async fn find_all(&self) -> Result<Vec<User>, RepositoryError> {
        // 既存のlist_usersメソッドを活用
        self.list_users().await
    }

    async fn delete(&self, id: &UserId) -> Result<(), RepositoryError> {
        // 既存のdelete_userメソッドを活用
        let deleted = self.delete_user(&id.to_string()).await?;
        if deleted {
            Ok(())
        } else {
            Err(RepositoryError::NotFound(format!("User not found: {}", id)))
        }
    }

    async fn exists(&self, id: &UserId) -> Result<bool, RepositoryError> {
        // find_by_idを使って存在確認
        let found = self.find_by_id(id).await?;
        Ok(found.is_some())
    }

    async fn count(&self) -> Result<u64, RepositoryError> {
        // find_allを使って件数取得
        let users = self.find_all().await?;
        Ok(users.len() as u64)
    }
}

/// メモリの中のプロフィールの文書にある、`id` の②
pub fn user_in(doc: &Automerge, id: &UserId) -> Result<Option<User>, AutomergeError> {
    Ok(read_collection(doc, &USERS)?
        .into_iter()
        .find(|user| user.id == *id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use flequit_model::types::id_types::UserId;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_user_repository() {
        let temp_dir = TempDir::new().unwrap();
        let repo = UserLocalAutomergeRepository::new(temp_dir.path().to_path_buf())
            .await
            .unwrap();

        // 初期状態では空
        let users = repo.list_users().await.unwrap();
        assert_eq!(users.len(), 0);

        // テスト用ユーザーID
        let user_id = UserId::new();

        // テスト用タイムスタンプ
        let timestamp = DateTime::<Utc>::from_timestamp(1717708800, 0).unwrap();

        // テスト用ユーザーを作成
        let test_user_id = UserId::new();
        let user = User {
            id: test_user_id,
            handle_id: "testuser".to_string(),
            display_name: "Test User".to_string(),
            email: Some("test@example.com".to_string()),
            avatar_url: None,
            bio: Some("Test bio".to_string()),
            timezone: Some("UTC".to_string()),
            is_active: true,
            created_at: timestamp,
            updated_at: timestamp,
            deleted: false,
            updated_by: user_id,
            signing_root: None,
            signing_keys: Vec::new(),
        };

        // Vec<User>の完全な保存/読み込みテスト
        repo.set_user(&user).await.unwrap();

        // 追加のテストユーザー2を作成
        let test_user_id2 = UserId::new();
        // テスト用タイムスタンプ2
        let timestamp2 = DateTime::<Utc>::from_timestamp(1717708800, 0).unwrap();

        let user2 = User {
            id: test_user_id2,
            handle_id: "seconduser".to_string(),
            display_name: "Second User".to_string(),
            email: Some("user2@example.com".to_string()),
            avatar_url: Some("https://example.com/avatar2.png".to_string()),
            bio: None,
            timezone: Some("Asia/Tokyo".to_string()),
            is_active: true,
            created_at: timestamp2,
            updated_at: timestamp2,
            deleted: false,
            updated_by: user_id,
            signing_root: None,
            signing_keys: Vec::new(),
        };

        repo.set_user(&user2).await.unwrap();

        // ユーザーリストを取得して検証
        let users = repo.list_users().await.unwrap();
        println!("Retrieved {} users", users.len());
        assert_eq!(users.len(), 2);

        // 各ユーザーのデータを検証
        let retrieved1 = repo
            .get_user(&test_user_id.to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retrieved1.handle_id, "testuser");
        assert_eq!(retrieved1.email, Some("test@example.com".to_string()));
        assert_eq!(retrieved1.display_name, "Test User".to_string());
        assert!(retrieved1.is_active);

        let retrieved2 = repo
            .get_user(&test_user_id2.to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retrieved2.handle_id, "seconduser");
        assert_eq!(retrieved2.email, Some("user2@example.com".to_string()));
        assert_eq!(retrieved2.display_name, "Second User".to_string());

        // 検索テスト
        let found_by_email = repo.find_by_email("test@example.com").await.unwrap();
        assert!(found_by_email.is_some());
        assert_eq!(found_by_email.unwrap().id, test_user_id);

        let found_by_username = repo.find_by_username("seconduser").await.unwrap();
        assert!(found_by_username.is_some());
        assert_eq!(found_by_username.unwrap().id, test_user_id2);

        let found_by_name_partial = repo.find_by_name_partial("test").await.unwrap();
        assert_eq!(found_by_name_partial.len(), 1);
        assert_eq!(found_by_name_partial[0].id, test_user_id);

        let found_by_display_name_partial =
            repo.find_by_display_name_partial("User").await.unwrap();
        assert_eq!(found_by_display_name_partial.len(), 2);

        // 削除テスト
        let deleted = repo.delete_user(&test_user_id2.to_string()).await.unwrap();
        assert!(deleted);

        let remaining_users = repo.list_users().await.unwrap();
        assert_eq!(remaining_users.len(), 1);
        assert_eq!(remaining_users[0].id, test_user_id);

        println!("Vec<User>の完全な保存/読み込みテストが成功しました！");
    }

    #[tokio::test]
    async fn test_repository_trait_implementation() {
        let temp_dir = TempDir::new().unwrap();
        let repo = UserLocalAutomergeRepository::new(temp_dir.path().to_path_buf())
            .await
            .unwrap();

        // Repository トレイトとして使用
        let repository: &dyn Repository<User, UserId> = &repo;

        // テスト用ユーザー作成
        let test_user_id = UserId::new();
        // テスト用タイムスタンプ
        let timestamp = DateTime::<Utc>::from_timestamp(1717708800, 0).unwrap();

        let user = User {
            id: test_user_id,
            handle_id: "repotestuser".to_string(),
            display_name: "Repository Test User".to_string(),
            email: Some("repo_test@example.com".to_string()),
            avatar_url: None,
            bio: None,
            timezone: None,
            is_active: true,
            created_at: timestamp,
            updated_at: timestamp,
            deleted: false,
            updated_by: test_user_id,
            signing_root: None,
            signing_keys: Vec::new(),
        };

        // Repository トレイトメソッドのテスト
        repository
            .save(&user, &test_user_id, &timestamp)
            .await
            .unwrap();

        let found = repository.find_by_id(&test_user_id).await.unwrap();
        assert!(found.is_some());
        assert_eq!(
            found.unwrap().email,
            Some("repo_test@example.com".to_string())
        );

        let exists = repository.exists(&test_user_id).await.unwrap();
        assert!(exists);

        let count = repository.count().await.unwrap();
        assert_eq!(count, 1);

        let all_users = repository.find_all().await.unwrap();
        assert_eq!(all_users.len(), 1);

        repository.delete(&test_user_id).await.unwrap();

        let exists_after_delete = repository.exists(&test_user_id).await.unwrap();
        assert!(!exists_after_delete);

        println!("Repository トレイトの実装テストが成功しました！");
    }
}
