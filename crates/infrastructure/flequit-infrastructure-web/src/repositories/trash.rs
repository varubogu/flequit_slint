//! ゴミ箱へ移すことと、戻すこと
//!
//! `deleted` を立てるか下ろすだけで、タスクのタグや担当者の関連には触らない。関連は、タスクとタグの両方が
//! 生きている間だけ数える（[`ProjectData::live_task_tags`]）。

use std::collections::BTreeSet;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use flequit_core::ports::infrastructure_repositories::{
    TransactionalDeletionPort, TransactionalRestorePort,
};
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::Task;
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::traits::Trackable;
use flequit_model::types::id_types::{ProjectId, TagId, TaskId, TaskListId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use flequit_web_api::ProjectEdit;

use super::entities::Stored;
use super::{Result, WebRepositories};
use crate::memory::ProjectData;

/// だれが、いつ
#[derive(Clone, Copy)]
pub(super) struct Stamp(pub UserId, pub DateTime<Utc>);

fn delete<E: Stored + Trackable>(entity: &E, Stamp(user, at): Stamp) -> ProjectEdit {
    let mut entity = entity.clone();
    entity.mark_deleted(user, at);
    entity.put()
}

fn restore<E: Stored + Trackable>(entity: &E, Stamp(user, at): Stamp) -> ProjectEdit {
    let mut entity = entity.clone();
    entity.mark_restored(user, at);
    entity.put()
}

/// ゴミ箱に無いもの
fn live<E: Stored>(data: &ProjectData, id: E::Id) -> Result<&E> {
    let found = E::table(data).get(&id).filter(|one| !one.is_deleted());
    found.ok_or_else(|| RepositoryError::NotFound(format!("{id:?}")))
}

/// ゴミ箱にあるもの
fn trashed<E: Stored>(data: &ProjectData, id: E::Id) -> Result<&E> {
    let found = E::table(data).get(&id).filter(|one| one.is_deleted());
    found.ok_or_else(|| RepositoryError::NotFound(format!("not found or not deleted: {id:?}")))
}

fn live_all<E: Stored>(data: &ProjectData) -> impl Iterator<Item = &E> {
    E::table(data).values().filter(|one| !one.is_deleted())
}

fn trashed_all<E: Stored>(data: &ProjectData) -> impl Iterator<Item = &E> {
    E::table(data).values().filter(|one| one.is_deleted())
}

/// タスクを子孫ごとゴミ箱へ移す
pub(super) fn delete_task(
    data: &ProjectData,
    task_id: TaskId,
    stamp: Stamp,
) -> Result<Vec<ProjectEdit>> {
    let task: &Task = live(data, task_id)?;
    let below = data.descendants(task_id, |child| !child.deleted);
    let below = below.iter().filter_map(|id| data.tasks.get(id));
    Ok(below
        .chain([task])
        .map(|task| delete(task, stamp))
        .collect())
}

/// `ids` のタスクを戻す。親が戻らないものは最上位にする
fn restore_tasks(data: &ProjectData, ids: &BTreeSet<TaskId>, stamp: Stamp) -> Vec<ProjectEdit> {
    let tasks = ids.iter().filter_map(|id| data.tasks.get(id));
    tasks
        .map(|task| {
            let has_parent = task
                .parent_task_id
                .is_none_or(|parent| ids.contains(&parent) || data.is_live_task(parent));
            let task = Task {
                parent_task_id: task.parent_task_id.filter(|_| has_parent),
                ..task.clone()
            };
            restore(&task, stamp)
        })
        .collect()
}

impl WebRepositories {
    /// `edits` が作る変更を書く。プロジェクト自身がゴミ箱にあっても、中身は探せる
    fn change(
        &self,
        project_id: &ProjectId,
        edits: impl FnOnce(&ProjectData) -> Result<Vec<ProjectEdit>>,
    ) -> Result<()> {
        self.shared.write(|state| {
            let data = state.projects.get(project_id);
            let data =
                data.ok_or_else(|| RepositoryError::NotFound(format!("Project: {project_id}")))?;
            let edits = edits(data)?;
            state.write_project(*project_id, edits)
        })
    }
}

#[async_trait]
impl TransactionalDeletionPort for WebRepositories {
    async fn delete_project_transactionally(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        let stamp = Stamp(*user_id, *timestamp);
        self.change(project_id, |data| {
            if data.project.deleted {
                return Err(RepositoryError::NotFound(format!("Project: {project_id}")));
            }
            let mut project = data.project.clone();
            project.mark_deleted(stamp.0, stamp.1);
            let mut edits: Vec<_> = live_all::<Task>(data)
                .map(|task| delete(task, stamp))
                .collect();
            edits.extend(live_all(data).map(|tag: &_| delete::<Tag>(tag, stamp)));
            edits.extend(live_all(data).map(|list: &_| delete::<TaskList>(list, stamp)));
            edits.push(ProjectEdit::PutProject(Box::new(project)));
            Ok(edits)
        })
    }

    async fn delete_task_transactionally(
        &self,
        project_id: &ProjectId,
        task_id: &TaskId,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        let stamp = Stamp(*user_id, *timestamp);
        self.change(project_id, |data| delete_task(data, *task_id, stamp))
    }

    async fn delete_task_list_transactionally(
        &self,
        project_id: &ProjectId,
        task_list_id: &TaskListId,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        let stamp = Stamp(*user_id, *timestamp);
        self.change(project_id, |data| {
            let list: &TaskList = live(data, *task_list_id)?;
            Ok(vec![delete(list, stamp)])
        })
    }

    async fn delete_tag_transactionally(
        &self,
        project_id: &ProjectId,
        tag_id: &TagId,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        let stamp = Stamp(*user_id, *timestamp);
        self.change(project_id, |data| {
            let tag: &Tag = live(data, *tag_id)?;
            Ok(vec![delete(tag, stamp)])
        })
    }
}

#[async_trait]
impl TransactionalRestorePort for WebRepositories {
    /// プロジェクトと一緒に、中のゴミ箱のものもすべて戻す
    async fn restore_project_transactionally(
        &self,
        project_id: &ProjectId,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        let stamp = Stamp(*user_id, *timestamp);
        self.change(project_id, |data| {
            if !data.project.deleted {
                return Err(RepositoryError::NotFound(format!(
                    "Project not found or not deleted: {project_id}"
                )));
            }
            let mut project = data.project.clone();
            project.mark_restored(stamp.0, stamp.1);
            let mut edits = vec![ProjectEdit::PutProject(Box::new(project))];
            edits.extend(trashed_all(data).map(|list: &_| restore::<TaskList>(list, stamp)));
            edits.extend(trashed_all(data).map(|tag: &_| restore::<Tag>(tag, stamp)));
            let tasks = trashed_all::<Task>(data).map(|task| task.id).collect();
            edits.extend(restore_tasks(data, &tasks, stamp));
            Ok(edits)
        })
    }

    async fn restore_task_transactionally(
        &self,
        project_id: &ProjectId,
        task_id: &TaskId,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        let stamp = Stamp(*user_id, *timestamp);
        self.change(project_id, |data| {
            let task: &Task = trashed(data, *task_id)?;
            // 同じ操作で消えたものは、同じ時刻を持つ
            let mut ids: BTreeSet<TaskId> = data
                .descendants(*task_id, |child| {
                    child.deleted && child.updated_at == task.updated_at
                })
                .into_iter()
                .collect();
            ids.insert(*task_id);
            Ok(restore_tasks(data, &ids, stamp))
        })
    }

    async fn restore_task_list_transactionally(
        &self,
        project_id: &ProjectId,
        task_list_id: &TaskListId,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        let stamp = Stamp(*user_id, *timestamp);
        self.change(project_id, |data| {
            let list: &TaskList = trashed(data, *task_list_id)?;
            Ok(vec![restore(list, stamp)])
        })
    }

    async fn restore_tag_transactionally(
        &self,
        project_id: &ProjectId,
        tag_id: &TagId,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        let stamp = Stamp(*user_id, *timestamp);
        self.change(project_id, |data| {
            let tag: &Tag = trashed(data, *tag_id)?;
            Ok(vec![restore(tag, stamp)])
        })
    }
}
