//! メモリの中のプロジェクトの文書を読む
//!
//! リポジトリはディスク上の文書（`DocumentManager`）を読み書きする。ここは、同期サーバが荷から組み立てた文書のように、
//! ファイルの無い文書から、使われているものだけをまとめて読む。

use std::collections::HashMap;

use automerge::{Automerge, ROOT, ReadDoc};
use chrono::{DateTime, Utc};
use flequit_model::models::task_projects::member::Member;
use flequit_model::models::task_projects::project::Project;
use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::Task;
use flequit_model::models::task_projects::task_assignment::TaskAssignment;
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::models::task_projects::task_recurrence::TaskRecurrence;
use flequit_model::models::task_projects::task_tag::TaskTag;
use flequit_model::types::id_types::{ProjectId, RecurrenceRuleId, TagId, TaskId, UserId};
use flequit_model::types::project_types::ProjectStatus;
use serde::de::DeserializeOwned;

use super::collections::MEMBERS;
use super::collections::RECURRENCE_RULES;
use super::collections::TAGS;
use super::collections::TASK_LISTS;
use super::collections::TASKS;
use super::collections::{TASK_ASSIGNMENTS, to_task_assignment};
use super::collections::{TASK_RECURRENCES, to_task_recurrence};
use super::collections::{TASK_TAGS, to_task_tag};
use crate::ContentError;
use crate::collection::read_collection;
use crate::json::read::read_value;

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
    pub fn read(doc: &Automerge) -> Result<Option<Self>, ContentError> {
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

/// プロジェクトの文書にあるものすべて。削除済みのものも、関連も、文書にあるままの形で含む
#[derive(Debug, Clone)]
pub struct ProjectRecords {
    pub project: Project,
    pub members: Vec<Member>,
    pub task_lists: Vec<TaskList>,
    pub tags: Vec<Tag>,
    pub tasks: Vec<Task>,
    pub recurrence_rules: Vec<RecurrenceRule>,
    pub task_tags: Vec<TaskTag>,
    pub task_assignments: Vec<TaskAssignment>,
    pub task_recurrences: Vec<TaskRecurrence>,
}

impl ProjectRecords {
    /// プロジェクトの基本情報がまだ無ければ `None`
    pub fn read(doc: &Automerge) -> Result<Option<Self>, ContentError> {
        let Some(project) = read_project(doc)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            project,
            members: read_collection(doc, &MEMBERS)?,
            task_lists: read_collection(doc, &TASK_LISTS)?,
            tags: read_collection(doc, &TAGS)?,
            tasks: read_collection(doc, &TASKS)?,
            recurrence_rules: read_collection(doc, &RECURRENCE_RULES)?,
            task_tags: read_collection(doc, &TASK_TAGS)?
                .into_iter()
                .map(to_task_tag)
                .collect(),
            task_assignments: read_collection(doc, &TASK_ASSIGNMENTS)?
                .into_iter()
                .map(to_task_assignment)
                .collect(),
            task_recurrences: read_collection(doc, &TASK_RECURRENCES)?
                .into_iter()
                .map(to_task_recurrence)
                .collect(),
        }))
    }
}

/// ドキュメント直下の 1 つの値。無いか null なら `None`
fn read_field<T: DeserializeOwned>(
    doc: &impl ReadDoc,
    key: &str,
) -> Result<Option<T>, ContentError> {
    match doc.get(ROOT, key)? {
        Some((value, obj)) => Ok(serde_json::from_value(read_value(doc, &value, &obj))?),
        None => Ok(None),
    }
}

/// ドキュメント直下のプロジェクト基本情報を読む。必須の値（ID・名前・作成日時・更新日時）が無ければ `None`
pub fn read_project(doc: &impl ReadDoc) -> Result<Option<Project>, ContentError> {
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

/// ドキュメント直下に置く、プロジェクトの基本情報
pub fn project_fields(
    project: &Project,
) -> Result<[(&'static str, serde_json::Value); 12], serde_json::Error> {
    use serde_json::to_value as json;

    Ok([
        ("id", json(project.id.to_string())?),
        ("name", json(&project.name)?),
        ("description", json(&project.description)?),
        ("color", json(&project.color)?),
        ("order_index", json(project.order_index)?),
        ("is_archived", json(project.is_archived)?),
        ("status", json(&project.status)?),
        ("owner_id", json(project.owner_id)?),
        ("created_at", json(project.created_at)?),
        ("updated_at", json(project.updated_at)?),
        ("updated_by", json(project.updated_by)?),
        ("deleted", json(project.deleted)?),
    ])
}
