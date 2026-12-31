//! 自分がピン留めしたタグ

use std::sync::Arc;

use async_trait::async_trait;
use flequit_core::ports::infrastructure_repositories::TagBookmarkRepositoryPort;
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::types::id_types::{ProjectId, TagBookmarkId, TagId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use flequit_web_api::{Edits, PreferencesEdit};

use super::Result;
use crate::state::{Shared, State};

#[derive(Debug)]
pub struct Bookmarks(pub(crate) Arc<Shared>);

fn put(bookmark: TagBookmark) -> PreferencesEdit {
    PreferencesEdit::PutTagBookmark(Box::new(bookmark))
}

fn write(state: &mut State, edits: Vec<PreferencesEdit>) -> Result<()> {
    state.write(vec![Edits::Preferences { edits }])
}

fn by_id(state: &State, id: &TagBookmarkId) -> Option<TagBookmark> {
    let mut all = state.bookmarks.values();
    all.find(|one| one.id == *id).cloned()
}

impl Bookmarks {
    /// 並べた順の一覧。ゴミ箱にあるタグのものは出さない
    fn find(&self, accept: impl Fn(&TagBookmark) -> bool) -> Vec<TagBookmark> {
        let mut found: Vec<TagBookmark> = self.0.with(|state| {
            let is_shown = |one: &&TagBookmark| {
                let project = state.project(&one.project_id);
                project.is_some_and(|data| data.is_live_tag(one.tag_id)) && accept(one)
            };
            state.bookmarks.values().filter(is_shown).cloned().collect()
        });
        found.sort_by_key(|one| one.order_index);
        found
    }
}

#[async_trait]
impl TagBookmarkRepositoryPort for Bookmarks {
    async fn create(&self, bookmark: &TagBookmark) -> Result<()> {
        self.0
            .write(|state| write(state, vec![put(bookmark.clone())]))
    }

    async fn find_by_id(&self, id: &TagBookmarkId) -> Result<Option<TagBookmark>> {
        Ok(self.0.with(|state| by_id(state, id)))
    }

    async fn find_by_user_project_tag(
        &self,
        user_id: &UserId,
        project_id: &ProjectId,
        tag_id: &TagId,
    ) -> Result<Option<TagBookmark>> {
        let found = self.find_by_project_and_tag(project_id, tag_id).await?;
        Ok(found.into_iter().find(|one| one.user_id == *user_id))
    }

    async fn find_by_user_and_project(
        &self,
        user_id: &UserId,
        project_id: &ProjectId,
    ) -> Result<Vec<TagBookmark>> {
        Ok(self.find(|one| one.user_id == *user_id && one.project_id == *project_id))
    }

    async fn find_by_user(&self, user_id: &UserId) -> Result<Vec<TagBookmark>> {
        Ok(self.find(|one| one.user_id == *user_id))
    }

    async fn find_by_project_and_tag(
        &self,
        project_id: &ProjectId,
        tag_id: &TagId,
    ) -> Result<Vec<TagBookmark>> {
        Ok(self.find(|one| one.project_id == *project_id && one.tag_id == *tag_id))
    }

    async fn update(&self, bookmark: &TagBookmark) -> Result<()> {
        self.update_bulk(std::slice::from_ref(bookmark)).await
    }

    /// 変わるのは順番だけ
    async fn update_bulk(&self, bookmarks: &[TagBookmark]) -> Result<()> {
        self.0.write(|state| {
            let mut edits = Vec::with_capacity(bookmarks.len());
            for bookmark in bookmarks {
                let known = by_id(state, &bookmark.id).ok_or_else(|| {
                    RepositoryError::NotFound(format!("TagBookmark: {}", bookmark.id))
                })?;
                edits.push(put(TagBookmark {
                    order_index: bookmark.order_index,
                    updated_at: bookmark.updated_at,
                    ..known
                }));
            }
            write(state, edits)
        })
    }

    async fn delete(&self, id: &TagBookmarkId) -> Result<()> {
        self.0.write(|state| match by_id(state, id) {
            Some(TagBookmark {
                project_id, tag_id, ..
            }) => write(
                state,
                vec![PreferencesEdit::RemoveTagBookmark { project_id, tag_id }],
            ),
            None => Ok(()),
        })
    }

    async fn get_max_order_index(&self, user_id: &UserId, project_id: &ProjectId) -> Result<i32> {
        let all = self.find_by_user_and_project(user_id, project_id).await?;
        Ok(all.iter().map(|one| one.order_index).max().unwrap_or(-1))
    }
}
