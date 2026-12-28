use async_trait::async_trait;
use flequit_core::ports::infrastructure_repositories::TagBookmarkRepositoryPort;
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::types::id_types::{ProjectId, TagBookmarkId, TagId, UserId};
use flequit_types::errors::repository_error::RepositoryError;

use crate::infrastructure::user_preferences::tag_bookmark::TagBookmarkLocalSqliteRepository;

#[async_trait]
impl TagBookmarkRepositoryPort for TagBookmarkLocalSqliteRepository {
    async fn create(&self, bookmark: &TagBookmark) -> Result<(), RepositoryError> {
        self.create(bookmark).await
    }

    async fn find_by_id(&self, id: &TagBookmarkId) -> Result<Option<TagBookmark>, RepositoryError> {
        self.find_by_id(id).await
    }

    async fn find_by_user_project_tag(
        &self,
        user_id: &UserId,
        project_id: &ProjectId,
        tag_id: &TagId,
    ) -> Result<Option<TagBookmark>, RepositoryError> {
        self.find_by_user_project_tag(user_id, project_id, tag_id)
            .await
    }

    async fn find_by_user_and_project(
        &self,
        user_id: &UserId,
        project_id: &ProjectId,
    ) -> Result<Vec<TagBookmark>, RepositoryError> {
        self.find_by_user_and_project(user_id, project_id).await
    }

    async fn find_by_user(&self, user_id: &UserId) -> Result<Vec<TagBookmark>, RepositoryError> {
        self.find_by_user(user_id).await
    }

    async fn find_by_project_and_tag(
        &self,
        project_id: &ProjectId,
        tag_id: &TagId,
    ) -> Result<Vec<TagBookmark>, RepositoryError> {
        self.find_by_project_and_tag(project_id, tag_id).await
    }

    async fn update(&self, bookmark: &TagBookmark) -> Result<(), RepositoryError> {
        self.update(bookmark).await
    }

    async fn update_bulk(&self, bookmarks: &[TagBookmark]) -> Result<(), RepositoryError> {
        self.update_bulk(bookmarks).await
    }

    async fn delete(&self, id: &TagBookmarkId) -> Result<(), RepositoryError> {
        self.delete(id).await
    }

    async fn get_max_order_index(
        &self,
        user_id: &UserId,
        project_id: &ProjectId,
    ) -> Result<i32, RepositoryError> {
        self.get_max_order_index(user_id, project_id).await
    }
}
