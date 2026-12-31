//! 複数の書き込みからなる操作
//!
//! 手元の写しで最後まで組み立ててから、1 つの要求として書く。途中で失敗したら、何も変わらない。

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use flequit_core::ports::infrastructure_repositories::{ProjectWrite, TransactionalWritePort};
use flequit_model::models::task_projects::task_assignment::TaskAssignment;
use flequit_model::models::task_projects::task_recurrence::TaskRecurrence;
use flequit_model::models::task_projects::task_tag::TaskTag;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use flequit_web_api::ProjectEdit;

use super::entities::Stored;
use super::relations::Relation;
use super::trash::{Stamp, delete_task};
use super::{Result, WebRepositories};
use crate::memory::ProjectData;

/// `write` が `data` に対してする変更
fn edits_of(
    data: &ProjectData,
    write: ProjectWrite,
    stamp @ Stamp(user, now): Stamp,
) -> Result<Vec<ProjectEdit>> {
    Ok(match write {
        ProjectWrite::SaveTask(task) => task.saved(data, user, now),
        ProjectWrite::DeleteTask(id) => delete_task(data, id, stamp)?,
        ProjectWrite::SaveTag(tag) => tag.saved(data, user, now),
        ProjectWrite::AddTaskTag { task_id, tag_id } => {
            let known = data.task_tags.get(&(task_id, tag_id));
            match known.is_some_and(|one| !one.deleted) {
                true => Vec::new(),
                false => vec![TaskTag::put(task_id, tag_id, user, now)],
            }
        }
        ProjectWrite::AddTaskAssignment { task_id, assignee } => {
            let known = data.assignments.get(&(task_id, assignee));
            match known.is_some_and(|one| !one.deleted) {
                true => Vec::new(),
                false => vec![TaskAssignment::put(task_id, assignee, user, now)],
            }
        }
        ProjectWrite::SaveRecurrenceRule(rule) => rule.saved(data, user, now),
        ProjectWrite::DeleteRecurrenceRule(id) => vec![ProjectEdit::RemoveRecurrenceRule(id)],
        ProjectWrite::SetTaskRecurrence { task_id, rule_id } => {
            vec![TaskRecurrence::put(task_id, rule_id, user, now)]
        }
        ProjectWrite::ClearTaskRecurrence(task_id) => match data.recurrences.get(&task_id) {
            Some(_) => vec![ProjectEdit::RemoveTaskRecurrence { task_id }],
            None => Vec::new(),
        },
    })
}

#[async_trait]
impl TransactionalWritePort for WebRepositories {
    async fn write_transactionally(
        &self,
        project_id: &ProjectId,
        writes: Vec<ProjectWrite>,
        user_id: &UserId,
        timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        self.shared.write(|state| {
            let data = state.project(project_id);
            let mut draft = data
                .ok_or_else(|| RepositoryError::NotFound(format!("Project: {project_id}")))?
                .clone();
            let mut all = Vec::new();
            for write in writes {
                // 後の書き込みは、前の書き込みの結果を見る
                let edits = edits_of(&draft, write, Stamp(*user_id, *timestamp))?;
                for edit in &edits {
                    draft.apply(edit, *user_id, *timestamp);
                }
                all.extend(edits);
            }
            state.write_project(*project_id, all)
        })
    }
}
