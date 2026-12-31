//! プロジェクトの中のもの（タスクリスト・タグ・タスク・繰り返しのルール）

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::marker::PhantomData;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use flequit_core::ports::infrastructure_repositories::TagRepositoryExt;
use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::Task;
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::models::task_projects::task_tag::TaskTag;
use flequit_model::types::id_types::{
    ProjectId, RecurrenceRuleId, TagId, TaskId, TaskListId, UserId,
};
use flequit_repository::repositories::project_patchable_trait::ProjectPatchable;
use flequit_repository::repositories::project_repository_trait::ProjectRepository;
use flequit_types::errors::repository_error::RepositoryError;
use flequit_web_api::{Edits, PreferencesEdit, ProjectEdit};

use super::Result;
use crate::memory::ProjectData;
use crate::state::Shared;

/// メモリに ID で持つもの。置き場と、変更の表し方
pub trait Stored: Clone + Debug + Send + Sync + 'static {
    type Id: Copy + Ord + Debug + Send + Sync + 'static;

    fn table(data: &ProjectData) -> &BTreeMap<Self::Id, Self>;
    fn put(self) -> ProjectEdit;
    fn remove(id: Self::Id) -> ProjectEdit;
    fn is_deleted(&self) -> bool;
    /// 一覧での順。無いものが先
    fn order(&self) -> Option<i32>;

    /// 一覧に出さない
    fn is_archived(&self) -> bool {
        false
    }

    /// 関連から読む項目を埋める
    fn fill(&mut self, _data: &ProjectData) {}

    /// 保存で変わるもの
    fn saved(self, _data: &ProjectData, _user: UserId, _now: DateTime<Utc>) -> Vec<ProjectEdit> {
        vec![self.put()]
    }
}

impl Stored for TaskList {
    type Id = TaskListId;

    fn table(data: &ProjectData) -> &BTreeMap<TaskListId, Self> {
        &data.task_lists
    }

    fn put(self) -> ProjectEdit {
        ProjectEdit::PutTaskList(Box::new(self))
    }

    fn remove(id: TaskListId) -> ProjectEdit {
        ProjectEdit::RemoveTaskList(id)
    }

    fn is_deleted(&self) -> bool {
        self.deleted
    }

    fn order(&self) -> Option<i32> {
        Some(self.order_index)
    }

    fn is_archived(&self) -> bool {
        self.is_archived
    }
}

impl Stored for Tag {
    type Id = TagId;

    fn table(data: &ProjectData) -> &BTreeMap<TagId, Self> {
        &data.tags
    }

    fn put(self) -> ProjectEdit {
        ProjectEdit::PutTag(Box::new(self))
    }

    fn remove(id: TagId) -> ProjectEdit {
        ProjectEdit::RemoveTag(id)
    }

    fn is_deleted(&self) -> bool {
        self.deleted
    }

    fn order(&self) -> Option<i32> {
        self.order_index
    }
}

impl Stored for RecurrenceRule {
    type Id = RecurrenceRuleId;

    fn table(data: &ProjectData) -> &BTreeMap<RecurrenceRuleId, Self> {
        &data.rules
    }

    fn put(self) -> ProjectEdit {
        ProjectEdit::PutRecurrenceRule(Box::new(self))
    }

    fn remove(id: RecurrenceRuleId) -> ProjectEdit {
        ProjectEdit::RemoveRecurrenceRule(id)
    }

    fn is_deleted(&self) -> bool {
        self.deleted
    }

    fn order(&self) -> Option<i32> {
        None
    }
}

impl Stored for Task {
    type Id = TaskId;

    fn table(data: &ProjectData) -> &BTreeMap<TaskId, Self> {
        &data.tasks
    }

    fn put(self) -> ProjectEdit {
        ProjectEdit::PutTask(Box::new(self))
    }

    fn remove(id: TaskId) -> ProjectEdit {
        ProjectEdit::RemoveTask(id)
    }

    fn is_deleted(&self) -> bool {
        self.deleted
    }

    fn order(&self) -> Option<i32> {
        Some(self.order_index)
    }

    fn is_archived(&self) -> bool {
        self.is_archived
    }

    fn fill(&mut self, data: &ProjectData) {
        self.tag_ids = data
            .live_task_tags()
            .filter(|one| one.task_id == self.id)
            .map(|one| one.tag_id)
            .collect();
        self.assigned_user_ids = data
            .live_assignments()
            .filter(|one| one.task_id == self.id)
            .map(|one| one.user_id)
            .collect();
    }

    /// アプリと同じく、タグはタスクの値に合わせ、担当者は関連からだけ変える
    fn saved(mut self, data: &ProjectData, user: UserId, now: DateTime<Utc>) -> Vec<ProjectEdit> {
        let (id, tags) = (self.id, std::mem::take(&mut self.tag_ids));
        // 読んだときに関連から埋めた値で、文書の値を書き換えない
        let before = data.tasks.get(&id);
        self.tag_ids = before.map_or_else(Vec::new, |task| task.tag_ids.clone());
        self.assigned_user_ids =
            before.map_or_else(Vec::new, |task| task.assigned_user_ids.clone());
        let mut edits = vec![self.put()];

        let of_task = data.task_tags.values().filter(|one| one.task_id == id);
        // ゴミ箱のタグとの関連は残す。タグを戻したときに、また付く
        let removed =
            of_task.filter(|one| data.is_live_tag(one.tag_id) && !tags.contains(&one.tag_id));
        edits.extend(removed.map(|one| ProjectEdit::RemoveTaskTag {
            task_id: id,
            tag_id: one.tag_id,
        }));
        for tag_id in tags {
            let known = data.task_tags.get(&(id, tag_id));
            if known.is_some_and(|one| !one.deleted) {
                continue;
            }
            if !data.is_live_tag(tag_id) {
                tracing::warn!(%tag_id, "a task was saved with a tag that does not exist");
                continue;
            }
            edits.push(ProjectEdit::PutTaskTag(Box::new(TaskTag {
                task_id: id,
                tag_id,
                created_at: now,
                updated_at: now,
                deleted: false,
                updated_by: user,
            })));
        }
        edits
    }
}

/// [`Stored`] のリポジトリ
#[derive(Debug)]
pub struct Entities<E> {
    shared: Arc<Shared>,
    entity: PhantomData<E>,
}

impl<E> Entities<E> {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            entity: PhantomData,
        }
    }
}

fn unknown(project_id: &ProjectId) -> RepositoryError {
    RepositoryError::NotFound(format!("Project: {project_id}"))
}

#[async_trait]
impl<E: Stored> ProjectRepository<E, E::Id> for Entities<E> {
    async fn save(
        &self,
        project_id: &ProjectId,
        entity: &E,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        self.shared.write(|state| {
            let data = state
                .project(project_id)
                .ok_or_else(|| unknown(project_id))?;
            let edits = entity.clone().saved(data, *user_id, *timestamp);
            state.write_project(*project_id, edits)
        })
    }

    async fn find_by_id(&self, project_id: &ProjectId, id: &E::Id) -> Result<Option<E>> {
        Ok(self.shared.with(|state| {
            let data = state.project(project_id)?;
            let mut entity = E::table(data)
                .get(id)
                .filter(|one| !one.is_deleted())?
                .clone();
            entity.fill(data);
            Some(entity)
        }))
    }

    async fn find_all(&self, project_id: &ProjectId) -> Result<Vec<E>> {
        let mut all: Vec<E> = self.shared.with(|state| {
            let Some(data) = state.project(project_id) else {
                return Vec::new();
            };
            let shown = E::table(data)
                .values()
                .filter(|one| !one.is_deleted() && !one.is_archived());
            shown
                .cloned()
                .map(|mut entity| {
                    entity.fill(data);
                    entity
                })
                .collect()
        });
        all.sort_by_key(Stored::order);
        Ok(all)
    }

    async fn delete(&self, project_id: &ProjectId, id: &E::Id) -> Result<()> {
        self.shared
            .write(|state| state.write_project(*project_id, vec![E::remove(*id)]))
    }

    async fn exists(&self, project_id: &ProjectId, id: &E::Id) -> Result<bool> {
        Ok(self.find_by_id(project_id, id).await?.is_some())
    }

    async fn count(&self, project_id: &ProjectId) -> Result<u64> {
        Ok(self.shared.with(|state| {
            let data = state.project(project_id);
            let live = |data| E::table(data).values().filter(|one| !one.is_deleted());
            data.map_or(0, |data| live(data).count() as u64)
        }))
    }
}

impl<E: Stored> ProjectPatchable<E, E::Id> for Entities<E> {}

#[async_trait]
impl TagRepositoryExt for Entities<Tag> {
    async fn delete_with_relations(&self, project_id: &ProjectId, tag_id: &TagId) -> Result<()> {
        let (project_id, tag_id) = (*project_id, *tag_id);
        self.shared.write(|state| {
            let data = state
                .project(&project_id)
                .ok_or_else(|| unknown(&project_id))?;
            let relations = data.task_tags.keys().filter(|(_, tag)| *tag == tag_id);
            let mut edits: Vec<ProjectEdit> = relations
                .map(|(task_id, tag_id)| ProjectEdit::RemoveTaskTag {
                    task_id: *task_id,
                    tag_id: *tag_id,
                })
                .collect();
            edits.push(ProjectEdit::RemoveTag(tag_id));
            let mut all = vec![Edits::Project { project_id, edits }];
            if state.bookmarks.contains_key(&(project_id, tag_id)) {
                all.push(Edits::Preferences {
                    edits: vec![PreferencesEdit::RemoveTagBookmark { project_id, tag_id }],
                });
            }
            state.write(all)
        })
    }
}
