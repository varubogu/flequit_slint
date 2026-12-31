//! プロジェクトの文書に置く集合

use chrono::{DateTime, Utc};
use flequit_model::models::task_projects::date_condition::DateCondition;
use flequit_model::models::task_projects::member::Member;
use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::Task;
use flequit_model::models::task_projects::task_assignment::TaskAssignment;
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::models::task_projects::task_recurrence::TaskRecurrence;
use flequit_model::models::task_projects::task_tag::TaskTag;
use flequit_model::models::task_projects::weekday_condition::WeekdayCondition;
use flequit_model::types::id_types::{RecurrenceRuleId, TagId, TaskId, UserId};
use serde::{Deserialize, Serialize};

use crate::collection::{Collection, relation_key};

/// プロジェクトドキュメント内のメンバー（キーはユーザー ID。1 ユーザーにつき 1 件）
pub const MEMBERS: Collection<Member> =
    Collection::new("members", |member| member.user_id.to_string());

/// プロジェクトドキュメント内のタスクリスト（キーはタスクリスト ID）
pub const TASK_LISTS: Collection<TaskList> =
    Collection::new("task_lists", |task_list| task_list.id.to_string());

/// プロジェクトドキュメント内のタスク（キーはタスク ID）
pub const TASKS: Collection<Task> = Collection::new("tasks", |task| task.id.to_string());

/// プロジェクトドキュメント内のタグ（キーはタグ ID）
pub const TAGS: Collection<Tag> = Collection::new("tags", |tag| tag.id.to_string());

/// プロジェクトドキュメント内の繰り返しルール（キーはルール ID）
pub const RECURRENCE_RULES: Collection<RecurrenceRule> =
    Collection::new("recurrence_rules", |rule| rule.id.to_string());

/// プロジェクトドキュメント内の日付条件（キーは日付条件 ID）
pub const DATE_CONDITIONS: Collection<DateCondition> =
    Collection::new("date_conditions", |condition| condition.id.to_string());

/// プロジェクトドキュメント内の曜日条件（キーは曜日条件 ID）
pub const WEEKDAY_CONDITIONS: Collection<WeekdayCondition> =
    Collection::new("weekday_conditions", |condition| condition.id.to_string());

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskTagRelation {
    pub task_id: String,
    pub tag_id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted: bool,
    pub updated_by: String,
}

/// プロジェクトドキュメント内のタスクとタグの関連（キーは `{task_id}:{tag_id}`）
pub const TASK_TAGS: Collection<TaskTagRelation> = Collection::new("task_tags", |relation| {
    relation_key(&relation.task_id, &relation.tag_id)
});

pub fn to_task_tag(relation: TaskTagRelation) -> TaskTag {
    TaskTag {
        task_id: TaskId::from(relation.task_id),
        tag_id: TagId::from(relation.tag_id),
        created_at: relation.created_at,
        updated_at: relation.updated_at,
        updated_by: UserId::from(relation.updated_by),
        deleted: relation.deleted,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskAssignmentRelation {
    pub task_id: String,
    pub user_id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub updated_by: String,
    pub deleted: bool,
}

/// プロジェクトドキュメント内のタスクとユーザーの割り当て（キーは `{task_id}:{user_id}`）
pub const TASK_ASSIGNMENTS: Collection<TaskAssignmentRelation> =
    Collection::new("task_assignments", |relation| {
        relation_key(&relation.task_id, &relation.user_id)
    });

pub fn to_task_assignment(relation: TaskAssignmentRelation) -> TaskAssignment {
    TaskAssignment {
        task_id: TaskId::from(relation.task_id),
        user_id: UserId::from(relation.user_id),
        created_at: relation.created_at,
        updated_at: relation.updated_at,
        updated_by: UserId::from(relation.updated_by),
        deleted: relation.deleted,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecurrenceRelation {
    pub task_id: String,
    pub recurrence_rule_id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub updated_by: String,
    pub deleted: bool,
}

/// プロジェクトドキュメント内のタスクと繰り返しルールの関連（キーはタスク ID。1 タスクに 1 ルール）
pub const TASK_RECURRENCES: Collection<TaskRecurrenceRelation> =
    Collection::new("task_recurrences", |relation| relation.task_id.clone());

pub fn to_task_recurrence(relation: TaskRecurrenceRelation) -> TaskRecurrence {
    TaskRecurrence {
        task_id: TaskId::from(relation.task_id),
        recurrence_rule_id: RecurrenceRuleId::from(relation.recurrence_rule_id),
        created_at: relation.created_at,
        updated_at: relation.updated_at,
        updated_by: UserId::from(relation.updated_by),
        deleted: relation.deleted,
    }
}
