//! User用SQLiteリポジトリ
//!
//! ユーザーデータのSQLiteベースでのCRUD操作を提供

use super::super::database_manager::DatabaseManager;
use crate::errors::sqlite_error::SQLiteError;
use crate::models::user::{ActiveModel as UserActiveModel, Column, Entity as UserEntity};
use crate::models::{DomainToSqliteConverter, SqliteModelConverter};
use chrono::{DateTime, Utc};
use flequit_model::models::users::user::User;
use flequit_model::traits::TransactionManager;
use flequit_model::types::id_types::UserId;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_repository::users::UserRepositoryTrait;
use flequit_types::errors::repository_error::RepositoryError;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect,
};
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::info;

/// User用SQLiteリポジトリ
#[derive(Debug)]
pub struct UserLocalSqliteRepository {
    db_manager: Arc<RwLock<DatabaseManager>>,
}

impl UserLocalSqliteRepository {
    /// 新しいUserRepositoryを作成
    pub fn new(db_manager: Arc<RwLock<DatabaseManager>>) -> Self {
        Self { db_manager }
    }

    /// メールアドレスでユーザーを検索
    pub async fn find_by_email(&self, email: &str) -> Result<Option<User>, RepositoryError> {
        let db_manager = self.db_manager.read().await;
        let db = db_manager
            .get_connection()
            .await
            .map_err(RepositoryError::from)?;

        if let Some(model) = UserEntity::find()
            .filter(Column::Email.eq(email))
            .one(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?
        {
            let user = model
                .to_domain_model()
                .await
                .map_err(RepositoryError::Conversion)?;
            Ok(Some(user))
        } else {
            Ok(None)
        }
    }

    /// ユーザー名でユーザーを検索
    pub async fn find_by_handle_id(
        &self,
        handle_id: &str,
    ) -> Result<Option<User>, RepositoryError> {
        let db_manager = self.db_manager.read().await;
        let db = db_manager
            .get_connection()
            .await
            .map_err(RepositoryError::from)?;

        if let Some(model) = UserEntity::find()
            .filter(Column::HandleId.eq(handle_id))
            .one(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?
        {
            let user = model
                .to_domain_model()
                .await
                .map_err(RepositoryError::Conversion)?;
            Ok(Some(user))
        } else {
            Ok(None)
        }
    }

    /// 名前でユーザーを検索（部分一致）
    pub async fn find_by_name_partial(&self, name: &str) -> Result<Vec<User>, RepositoryError> {
        let db_manager = self.db_manager.read().await;
        let db = db_manager
            .get_connection()
            .await
            .map_err(RepositoryError::from)?;

        let models = UserEntity::find()
            .filter(Column::HandleId.contains(name))
            .order_by_asc(Column::HandleId)
            .all(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;

        let mut users = Vec::new();
        for model in models {
            let user = model
                .to_domain_model()
                .await
                .map_err(RepositoryError::Conversion)?;
            users.push(user);
        }

        Ok(users)
    }

    /// 表示名でユーザーを検索（部分一致）
    pub async fn find_by_display_name_partial(
        &self,
        display_name: &str,
    ) -> Result<Vec<User>, RepositoryError> {
        let db_manager = self.db_manager.read().await;
        let db = db_manager
            .get_connection()
            .await
            .map_err(RepositoryError::from)?;

        let models = UserEntity::find()
            .filter(Column::DisplayName.contains(display_name))
            .order_by_asc(Column::DisplayName)
            .all(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;

        let mut users = Vec::new();
        for model in models {
            let user = model
                .to_domain_model()
                .await
                .map_err(RepositoryError::Conversion)?;
            users.push(user);
        }

        Ok(users)
    }

    /// 最近作成されたユーザーを取得
    pub async fn find_recent_users(&self, limit: u64) -> Result<Vec<User>, RepositoryError> {
        let db_manager = self.db_manager.read().await;
        let db = db_manager
            .get_connection()
            .await
            .map_err(RepositoryError::from)?;

        let models = UserEntity::find()
            .order_by_desc(Column::CreatedAt)
            .limit(limit)
            .all(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;

        let mut users = Vec::new();
        for model in models {
            let user = model
                .to_domain_model()
                .await
                .map_err(RepositoryError::Conversion)?;
            users.push(user);
        }

        Ok(users)
    }
}

impl UserRepositoryTrait for UserLocalSqliteRepository {}

/// トランザクション内で実行する書き込み
///
/// 呼び出し側（統合リポジトリ）が Automerge 同期キューへの登録と同じ
/// トランザクションで実行するために使う。コミット・ロールバックは呼び出し側が行う。
impl UserLocalSqliteRepository {
    pub async fn save_with_txn(
        &self,
        txn: &sea_orm::DatabaseTransaction,
        user: &User,
        _user_id: &UserId,
        _timestamp: &DateTime<Utc>,
    ) -> Result<(), RepositoryError> {
        let db = txn;

        // 既存のユーザーをチェック（IDで）
        let existing = UserEntity::find_by_id(user.id.to_string())
            .one(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;

        if let Some(existing_model) = existing {
            // 更新
            let mut active_model: UserActiveModel = existing_model.into();
            let new_active = user
                .to_sqlite_model()
                .await
                .map_err(RepositoryError::Conversion)?;

            active_model.handle_id = new_active.handle_id;
            active_model.display_name = new_active.display_name;
            active_model.email = new_active.email;
            active_model.avatar_url = new_active.avatar_url;
            active_model.bio = new_active.bio;
            active_model.timezone = new_active.timezone;
            active_model.is_active = new_active.is_active;
            active_model.updated_at = new_active.updated_at;
            active_model.signing_root = new_active.signing_root;
            active_model.signing_keys = new_active.signing_keys;

            active_model
                .update(db)
                .await
                .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;
            Ok(())
        } else {
            // 新規作成
            let active_model = user
                .to_sqlite_model()
                .await
                .map_err(RepositoryError::Conversion)?;
            active_model
                .insert(db)
                .await
                .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;
            Ok(())
        }
    }

    pub async fn delete_with_txn(
        &self,
        txn: &sea_orm::DatabaseTransaction,
        id: &UserId,
    ) -> Result<(), RepositoryError> {
        let db = txn;

        UserEntity::delete_by_id(id.to_string())
            .exec(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Repository<User, UserId> for UserLocalSqliteRepository {
    async fn save(
        &self,
        user: &User,
        _user_id: &UserId,
        _timestamp: &DateTime<Utc>,
    ) -> Result<(), RepositoryError> {
        let db_manager = self.db_manager.read().await;
        let txn = db_manager.begin().await?;
        self.save_with_txn(&txn, user, _user_id, _timestamp).await?;
        db_manager.commit(txn).await
    }

    async fn find_by_id(&self, id: &UserId) -> Result<Option<User>, RepositoryError> {
        let db_manager = self.db_manager.read().await;
        let db = db_manager
            .get_connection()
            .await
            .map_err(RepositoryError::from)?;

        if let Some(model) = UserEntity::find_by_id(id.to_string())
            .one(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?
        {
            let user = model
                .to_domain_model()
                .await
                .map_err(RepositoryError::Conversion)?;
            Ok(Some(user))
        } else {
            Ok(None)
        }
    }

    async fn delete(&self, id: &UserId) -> Result<(), RepositoryError> {
        let db_manager = self.db_manager.read().await;
        let txn = db_manager.begin().await?;
        self.delete_with_txn(&txn, id).await?;
        db_manager.commit(txn).await
    }

    async fn find_all(&self) -> Result<Vec<User>, RepositoryError> {
        let db_manager = self.db_manager.read().await;
        let db = db_manager
            .get_connection()
            .await
            .map_err(RepositoryError::from)?;

        let models = UserEntity::find()
            .order_by_asc(Column::CreatedAt)
            .all(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;

        let mut users = Vec::new();
        for model in models {
            let user = model
                .to_domain_model()
                .await
                .map_err(RepositoryError::Conversion)?;
            users.push(user);
        }

        Ok(users)
    }

    async fn exists(&self, id: &UserId) -> Result<bool, RepositoryError> {
        info!("UserLocalSqliteRepository::exists");
        info!("{:?}", id);

        let db_manager = self.db_manager.read().await;
        let db = db_manager
            .get_connection()
            .await
            .map_err(RepositoryError::from)?;

        let count = UserEntity::find_by_id(id.to_string())
            .count(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;

        Ok(count > 0)
    }

    async fn count(&self) -> Result<u64, RepositoryError> {
        info!("UserLocalSqliteRepository::count");

        let db_manager = self.db_manager.read().await;
        let db = db_manager
            .get_connection()
            .await
            .map_err(RepositoryError::from)?;

        let count = UserEntity::find()
            .count(db)
            .await
            .map_err(|e| RepositoryError::from(SQLiteError::from(e)))?;
        Ok(count)
    }
}
