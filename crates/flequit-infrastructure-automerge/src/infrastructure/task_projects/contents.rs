//! メモリの中のプロジェクトの文書を読む
//!
//! リポジトリはディスク上の文書（`DocumentManager`）を読み書きする。ここは、同期サーバが荷から組み立てた文書のように、
//! ファイルの無い文書から、使われているものだけをまとめて読む。

use std::collections::HashMap;

use automerge::{Automerge, ROOT, ReadDoc};
use chrono::{DateTime, Utc};
use flequit_model::models::task_projects::project::Project;
use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::Task;
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::types::id_types::{ProjectId, RecurrenceRuleId, TagId, TaskId, UserId};
use flequit_model::types::project_types::ProjectStatus;
use serde::de::DeserializeOwned;

use super::recurrence_rule::RECURRENCE_RULES;
use super::tag::TAGS;
use super::task::TASKS;
use super::task_assignments::TASK_ASSIGNMENTS;
use super::task_list::TASK_LISTS;
use super::task_recurrence::TASK_RECURRENCES;
use super::task_tag::TASK_TAGS;
use crate::errors::automerge_error::AutomergeError;
use crate::infrastructure::collection::read_collection;
use crate::infrastructure::json::read::read_value;

/// プロジェクトの文書の中身。削除したものは含まない
#[derive(Debug, Clone)]
pub struct ProjectContents {
    pub project: Project,
    pub task_lists: Vec<TaskList>,
    pub tags: Vec<Tag>,
    /// タグと担当者は関連から入れてある
    pub tasks: Vec<Task>,
    /// 繰り返すタスクのルール
    pub recurrence_rules: HashMap<TaskId, RecurrenceRule>,
}

impl ProjectContents {
    /// プロジェクトの基本情報がまだ無ければ `None`
    pub fn read(doc: &Automerge) -> Result<Option<Self>, AutomergeError> {
        let Some(project) = read_project(doc)? else {
            return Ok(None);
        };
        let mut task_lists = read_collection(doc, &TASK_LISTS)?;
        task_lists.retain(|list| !list.deleted);
        let mut tags = read_collection(doc, &TAGS)?;
        tags.retain(|tag| !tag.deleted);

        let mut tag_ids: HashMap<TaskId, Vec<TagId>> = HashMap::new();
        for relation in read_collection(doc, &TASK_TAGS)? {
            let tag_id = TagId::from(relation.tag_id);
            if !relation.deleted && tags.iter().any(|tag| tag.id == tag_id) {
                tag_ids
                    .entry(TaskId::from(relation.task_id))
                    .or_default()
                    .push(tag_id);
            }
        }
        let mut assignees: HashMap<TaskId, Vec<UserId>> = HashMap::new();
        for relation in read_collection(doc, &TASK_ASSIGNMENTS)? {
            if !relation.deleted {
                assignees
                    .entry(TaskId::from(relation.task_id))
                    .or_default()
                    .push(UserId::from(relation.user_id));
            }
        }
        let rules: HashMap<RecurrenceRuleId, RecurrenceRule> =
            read_collection(doc, &RECURRENCE_RULES)?
                .into_iter()
                .map(|rule| (rule.id, rule))
                .collect();
        let mut relations = read_collection(doc, &TASK_RECURRENCES)?;
        relations.sort_by_key(|relation| relation.updated_at);
        let recurrence_rules = relations
            .into_iter()
            .filter(|relation| !relation.deleted)
            .filter_map(|relation| {
                let rule = rules.get(&RecurrenceRuleId::from(relation.recurrence_rule_id))?;
                Some((TaskId::from(relation.task_id), rule.clone()))
            })
            .collect();

        let tasks = read_collection(doc, &TASKS)?
            .into_iter()
            .filter(|task| !task.deleted)
            .map(|mut task| {
                task.tag_ids = tag_ids.remove(&task.id).unwrap_or_default();
                task.assigned_user_ids = assignees.remove(&task.id).unwrap_or_default();
                task
            })
            .collect();
        Ok(Some(Self {
            project,
            task_lists,
            tags,
            tasks,
            recurrence_rules,
        }))
    }
}

/// ドキュメント直下の 1 つの値。無いか null なら `None`
fn read_field<T: DeserializeOwned>(
    doc: &Automerge,
    key: &str,
) -> Result<Option<T>, AutomergeError> {
    match doc.get(ROOT, key)? {
        Some((value, obj)) => Ok(serde_json::from_value(read_value(doc, &value, &obj))?),
        None => Ok(None),
    }
}

/// ドキュメント直下のプロジェクト基本情報を読む。必須の値（ID・名前・作成日時・更新日時）が無ければ `None`
pub(super) fn read_project(doc: &Automerge) -> Result<Option<Project>, AutomergeError> {
    let created_at: Option<DateTime<Utc>> = read_field(doc, "created_at")?;
    let updated_at: Option<DateTime<Utc>> = read_field(doc, "updated_at")?;
    let status: Option<ProjectStatus> = read_field(doc, "status")?;
    let updated_by: Option<UserId> = read_field(doc, "updated_by")?;
    let (Some(id), Some(name), Some(created_at), Some(updated_at)) = (
        read_field::<String>(doc, "id")?,
        read_field(doc, "name")?,
        created_at,
        updated_at,
    ) else {
        return Ok(None);
    };
    Ok(Some(Project {
        id: ProjectId::from(id.clone()),
        name,
        description: read_field(doc, "description")?,
        color: read_field(doc, "color")?,
        order_index: read_field(doc, "order_index")?.unwrap_or(0),
        is_archived: read_field(doc, "is_archived")?.unwrap_or(false),
        status,
        owner_id: read_field(doc, "owner_id")?,
        created_at,
        updated_at,
        updated_by: updated_by.unwrap_or_else(|| UserId::from(id)),
        deleted: read_field(doc, "deleted")?.unwrap_or(false),
    }))
}
