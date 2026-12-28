//! タスクとほかのもの（タグ・担当者・繰り返しのルール）の関連

use std::fmt::Debug;
use std::marker::PhantomData;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use flequit_model::models::task_projects::task_assignment::TaskAssignment;
use flequit_model::models::task_projects::task_recurrence::TaskRecurrence;
use flequit_model::models::task_projects::task_tag::TaskTag;
use flequit_model::types::id_types::{ProjectId, RecurrenceRuleId, TagId, TaskId, UserId};
use flequit_repository::repositories::project_relation_repository_trait::ProjectRelationRepository;
use flequit_web_api::ProjectEdit;

use super::Result;
use crate::memory::ProjectData;
use crate::state::Shared;

/// タスクとの関連。置き場と、変更の表し方
pub trait Relation: Clone + Debug + Send + Sync + 'static {
    type Other: Copy + PartialEq + Debug + Send + Sync + 'static;

    fn task(&self) -> TaskId;
    fn other(&self) -> Self::Other;
    /// 使われているものだけ
    fn live(data: &ProjectData) -> Vec<&Self>;
    fn put(task: TaskId, other: Self::Other, user: UserId, now: DateTime<Utc>) -> ProjectEdit;
    fn remove(task: TaskId, other: Self::Other) -> ProjectEdit;
}

impl Relation for TaskTag {
    type Other = TagId;

    fn task(&self) -> TaskId {
        self.task_id
    }

    fn other(&self) -> TagId {
        self.tag_id
    }

    fn live(data: &ProjectData) -> Vec<&Self> {
        data.live_task_tags().collect()
    }

    fn put(task_id: TaskId, tag_id: TagId, user: UserId, now: DateTime<Utc>) -> ProjectEdit {
        ProjectEdit::PutTaskTag(Box::new(Self {
            task_id,
            tag_id,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: user,
        }))
    }

    fn remove(task_id: TaskId, tag_id: TagId) -> ProjectEdit {
        ProjectEdit::RemoveTaskTag { task_id, tag_id }
    }
}

impl Relation for TaskAssignment {
    type Other = UserId;

    fn task(&self) -> TaskId {
        self.task_id
    }

    fn other(&self) -> UserId {
        self.user_id
    }

    fn live(data: &ProjectData) -> Vec<&Self> {
        data.live_assignments().collect()
    }

    fn put(task_id: TaskId, user_id: UserId, user: UserId, now: DateTime<Utc>) -> ProjectEdit {
        ProjectEdit::PutTaskAssignment(Box::new(Self {
            task_id,
            user_id,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: user,
        }))
    }

    fn remove(task_id: TaskId, user_id: UserId) -> ProjectEdit {
        ProjectEdit::RemoveTaskAssignment { task_id, user_id }
    }
}

/// タスクごとに 1 つ。足すと、前のものと入れ替わる
impl Relation for TaskRecurrence {
    type Other = RecurrenceRuleId;

    fn task(&self) -> TaskId {
        self.task_id
    }

    fn other(&self) -> RecurrenceRuleId {
        self.recurrence_rule_id
    }

    fn live(data: &ProjectData) -> Vec<&Self> {
        data.live_recurrences().collect()
    }

    fn put(
        task_id: TaskId,
        recurrence_rule_id: RecurrenceRuleId,
        user: UserId,
        now: DateTime<Utc>,
    ) -> ProjectEdit {
        ProjectEdit::PutTaskRecurrence(Box::new(Self {
            task_id,
            recurrence_rule_id,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: user,
        }))
    }

    fn remove(task_id: TaskId, _rule: RecurrenceRuleId) -> ProjectEdit {
        ProjectEdit::RemoveTaskRecurrence { task_id }
    }
}

/// [`Relation`] のリポジトリ
#[derive(Debug)]
pub struct Relations<R> {
    shared: Arc<Shared>,
    relation: PhantomData<R>,
}

impl<R: Relation> Relations<R> {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            relation: PhantomData,
        }
    }

    fn find(&self, project_id: &ProjectId, accept: impl Fn(&R) -> bool) -> Vec<R> {
        self.shared.with(|state| {
            let data = state.project(project_id);
            let live = data.map(R::live).unwrap_or_default().into_iter();
            live.filter(|one| accept(one)).cloned().collect()
        })
    }

    fn drop_all(&self, project_id: &ProjectId, accept: impl Fn(&R) -> bool) -> Result<()> {
        let gone = self.find(project_id, accept);
        let edits: Vec<_> = gone
            .iter()
            .map(|one| R::remove(one.task(), one.other()))
            .collect();
        if edits.is_empty() {
            return Ok(());
        }
        self.shared
            .write(|state| state.write_project(*project_id, edits))
    }
}

#[async_trait]
impl<R: Relation> ProjectRelationRepository<R, TaskId, R::Other> for Relations<R> {
    async fn add(
        &self,
        project_id: &ProjectId,
        task: &TaskId,
        other: &R::Other,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        let is_there = |one: &R| one.task() == *task && one.other() == *other;
        if !self.find(project_id, is_there).is_empty() {
            return Ok(());
        }
        let edit = R::put(*task, *other, *user_id, *timestamp);
        self.shared
            .write(|state| state.write_project(*project_id, vec![edit]))
    }

    async fn remove(&self, project_id: &ProjectId, task: &TaskId, other: &R::Other) -> Result<()> {
        self.drop_all(project_id, |one| {
            one.task() == *task && one.other() == *other
        })
    }

    async fn remove_all(&self, project_id: &ProjectId, task: &TaskId) -> Result<()> {
        self.drop_all(project_id, |one| one.task() == *task)
    }

    async fn find_relations(&self, project_id: &ProjectId, task: &TaskId) -> Result<Vec<R>> {
        Ok(self.find(project_id, |one| one.task() == *task))
    }

    async fn exists(&self, project_id: &ProjectId, task: &TaskId) -> Result<bool> {
        Ok(self.count(project_id, task).await? > 0)
    }

    async fn count(&self, project_id: &ProjectId, task: &TaskId) -> Result<u64> {
        Ok(self.find_relations(project_id, task).await?.len() as u64)
    }

    async fn find_all(&self, project_id: &ProjectId) -> Result<Vec<R>> {
        Ok(self.find(project_id, |_| true))
    }

    async fn find_relation(
        &self,
        project_id: &ProjectId,
        task: &TaskId,
        other: &R::Other,
    ) -> Result<Option<R>> {
        let found = self.find(project_id, |one| {
            one.task() == *task && one.other() == *other
        });
        Ok(found.into_iter().next())
    }
}
