//! 文書を、SQLite にある内容に合わせる
//!
//! 同期キューの反映を諦めた変更（`failed`）は、文書に届かないまま残る。SQLite の今の内容との違いだけを
//! 書いて直す。文書を新しく作り直すことはしない。履歴と署名が切れて、ほかの端末と同期できなくなるため。
//!
//! SQLite に無いものを消すときは、ゴミ箱と同じく `deleted` にする。メンバーや起点のように SQLite へ
//! 置いていないものには触れない。
//!
//! 設計: `docs/ja/develop/design/data/automerge-sync-queue.md`「保存済みの内容で直す」

use std::collections::{HashMap, HashSet};

use automerge::ROOT;
use chrono::{DateTime, Utc};
use flequit_model::models::task_projects::project::Project;
use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::Task;
use flequit_model::models::task_projects::task_assignment::TaskAssignment;
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::models::task_projects::task_recurrence::TaskRecurrence;
use flequit_model::models::task_projects::task_tag::TaskTag;
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::models::users::user::User;
use flequit_model::traits::Trackable;
use flequit_model::types::id_types::{
    ProjectId, RecurrenceRuleId, TagId, TaskId, TaskListId, UserId,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use super::collection::{Collection, read_collection};
use super::draft::Draft;
use super::json::read::read_value;
use super::task_projects::contents::read_project;
use super::task_projects::recurrence_rule::RECURRENCE_RULES;
use super::task_projects::tag::TAGS;
use super::task_projects::task::TASKS;
use super::task_projects::task_assignments::TASK_ASSIGNMENTS;
use super::task_projects::task_list::TASK_LISTS;
use super::task_projects::task_recurrence::TASK_RECURRENCES;
use super::task_projects::task_tag::TASK_TAGS;
use super::user_preferences::tag_bookmark::TAG_BOOKMARKS;
use super::users::user::USERS;
use crate::errors::automerge_error::AutomergeError;

/// いつ・だれが書いたかの項目。これだけの違いは書かない（ほかの人の記録を自分の名前で書き直さないため）
const STAMPS: [&str; 3] = ["created_at", "updated_at", "updated_by"];

/// タスクに写してある関連。正本は関連の集合で、SQLite から読んだタスクには入っていないものがある
const TASK_COPIES: [&str; 3] = ["tag_ids", "assigned_user_ids", "recurrence_rule"];

/// SQLite にあるプロジェクトの内容。アーカイブしたものも含む
#[derive(Debug, Clone)]
pub struct ProjectSnapshot {
    pub project: Project,
    pub task_lists: Vec<TaskList>,
    pub tags: Vec<Tag>,
    /// `tag_ids` は関連から入れてある
    pub tasks: Vec<Task>,
    pub recurrence_rules: Vec<RecurrenceRule>,
    pub assignments: Vec<(TaskId, UserId)>,
    pub recurrences: Vec<(TaskId, RecurrenceRuleId)>,
}

impl Draft<'_> {
    /// プロジェクトの文書を `snapshot` に合わせる。`None` は、SQLite から消えていること
    pub fn mirror_project(
        &mut self,
        snapshot: Option<&ProjectSnapshot>,
        now: DateTime<Utc>,
    ) -> Result<(), AutomergeError> {
        let existing = read_project(&self.tx)?;
        let Some(snapshot) = snapshot else {
            return self.mirror_deleted_project(existing, now);
        };
        // 消したリストに、ほかの端末が足したタスク。SQLite はリストと一緒に消すが、リストを戻せば現れる
        let lists_in_trash: HashSet<TaskListId> = read_collection(&self.tx, &TASK_LISTS)?
            .into_iter()
            .filter(|list| list.deleted)
            .map(|list| list.id)
            .collect();
        self.mirror_project_fields(&snapshot.project, existing)?;
        self.mirror_entities(
            &TASK_LISTS,
            snapshot.task_lists.clone(),
            &[],
            |_| false,
            now,
        )?;
        self.mirror_entities(&TAGS, snapshot.tags.clone(), &[], |_| false, now)?;
        self.mirror_recurrence_rules(&snapshot.recurrence_rules)?;
        let tasks = self.tasks_to_write(snapshot)?;
        let is_hidden = |task: &Task| {
            task.list_id
                .is_some_and(|list| lists_in_trash.contains(&list))
        };
        self.mirror_entities(&TASKS, tasks, &TASK_COPIES, is_hidden, now)?;
        self.mirror_task_tags(snapshot, now)?;
        self.mirror_assignments(snapshot, now)?;
        self.mirror_recurrences(snapshot, now)
    }

    fn mirror_deleted_project(
        &mut self,
        existing: Option<Project>,
        now: DateTime<Utc>,
    ) -> Result<(), AutomergeError> {
        let Some(mut project) = existing.filter(|project| !project.deleted) else {
            return Ok(());
        };
        // 所有者でない人は、共有しているプロジェクトを消せない（書いても、ほかの端末は受け取らない）
        if project.owner_id.is_some_and(|owner| owner != self.user) {
            return Ok(());
        }
        self.mirror_entities(&TASKS, Vec::new(), &[], |_| false, now)?;
        self.mirror_entities(&TAGS, Vec::new(), &[], |_| false, now)?;
        self.mirror_entities(&TASK_LISTS, Vec::new(), &[], |_| false, now)?;
        project.mark_deleted(self.user, now);
        self.write_project(&project)
    }

    fn mirror_project_fields(
        &mut self,
        project: &Project,
        existing: Option<Project>,
    ) -> Result<(), AutomergeError> {
        let mut wanted = Project {
            updated_by: self.user,
            ..project.clone()
        };
        if let Some(existing) = existing {
            wanted.created_at = existing.created_at;
            // 所有者を変えられるのは、今の所有者だけ
            if existing.owner_id.is_some_and(|owner| owner != self.user) {
                wanted.owner_id = existing.owner_id;
            }
            if !differs(&existing, &wanted, &[])? {
                return Ok(());
            }
        }
        self.write_project(&wanted)
    }

    /// 集合を `wanted` に合わせる。`ignored` の項目の違いは見ない。`is_kept` のものは、無くても消さない
    fn mirror_entities<T>(
        &mut self,
        collection: &Collection<T>,
        wanted: Vec<T>,
        ignored: &[&str],
        is_kept: impl Fn(&T) -> bool,
        now: DateTime<Utc>,
    ) -> Result<(), AutomergeError>
    where
        T: Serialize + DeserializeOwned + Trackable,
    {
        let mut existing = self.by_key(collection)?;
        for entity in wanted {
            let key = collection.key_of(&entity);
            if let Some(existing) = existing.remove(&key)
                && !differs(&existing, &entity, ignored)?
            {
                continue;
            }
            self.put(collection, key, &entity)?;
        }
        for (key, mut entity) in existing {
            if !entity.is_deleted() && !is_kept(&entity) {
                entity.mark_deleted(self.user, now);
                self.put(collection, key, &entity)?;
            }
        }
        Ok(())
    }

    /// 文書にだけある繰り返しのルールは残す。どのタスクからも指されなければ使われない
    fn mirror_recurrence_rules(&mut self, rules: &[RecurrenceRule]) -> Result<(), AutomergeError> {
        let existing = self.by_key(&RECURRENCE_RULES)?;
        for rule in rules {
            let key = RECURRENCE_RULES.key_of(rule);
            let is_same = match existing.get(&key) {
                Some(existing) => !differs(existing, rule, &[])?,
                None => false,
            };
            if !is_same {
                self.put(&RECURRENCE_RULES, key, rule)?;
            }
        }
        Ok(())
    }

    /// SQLite のタスクに、文書にしか無い情報を足したもの
    fn tasks_to_write(&self, snapshot: &ProjectSnapshot) -> Result<Vec<Task>, AutomergeError> {
        let existing = self.by_key(&TASKS)?;
        let rules: HashMap<RecurrenceRuleId, &RecurrenceRule> = snapshot
            .recurrence_rules
            .iter()
            .map(|rule| (rule.id, rule))
            .collect();
        let mut assignees: HashMap<TaskId, Vec<UserId>> = HashMap::new();
        for (task, user) in &snapshot.assignments {
            assignees.entry(*task).or_default().push(*user);
        }
        let recurrences: HashMap<TaskId, RecurrenceRuleId> =
            snapshot.recurrences.iter().copied().collect();
        Ok(snapshot
            .tasks
            .iter()
            .cloned()
            .map(|mut task| {
                task.assigned_user_ids = assignees.remove(&task.id).unwrap_or_default();
                task.recurrence_rule = recurrences
                    .get(&task.id)
                    .and_then(|rule| rules.get(rule))
                    .map(|rule| (*rule).clone());
                // 取り込みは、親の無くなったタスクを SQLite でだけ最上位に置く
                if task.parent_task_id.is_none()
                    && let Some(parent) = existing
                        .get(&task.id.to_string())
                        .and_then(|existing| existing.parent_task_id)
                    && existing
                        .get(&parent.to_string())
                        .is_none_or(|parent| parent.deleted)
                {
                    task.parent_task_id = Some(parent);
                }
                task
            })
            .collect())
    }

    /// 消したタスクやタグへの関連は、ゴミ箱から戻すときのために残す
    fn mirror_task_tags(
        &mut self,
        snapshot: &ProjectSnapshot,
        now: DateTime<Utc>,
    ) -> Result<(), AutomergeError> {
        let tasks: HashSet<TaskId> = snapshot.tasks.iter().map(|task| task.id).collect();
        let tags: HashSet<TagId> = snapshot.tags.iter().map(|tag| tag.id).collect();
        let mut wanted: HashSet<(TaskId, TagId)> = snapshot
            .tasks
            .iter()
            .flat_map(|task| task.tag_ids.iter().map(|tag| (task.id, *tag)))
            .collect();
        for relation in read_collection(&self.tx, &TASK_TAGS)? {
            let task = TaskId::from(relation.task_id);
            let tag = TagId::from(relation.tag_id);
            if relation.deleted || wanted.remove(&(task, tag)) {
                continue;
            }
            if tasks.contains(&task) && tags.contains(&tag) {
                self.remove_task_tag(&task, &tag)?;
            }
        }
        for (task_id, tag_id) in wanted {
            self.put_task_tag(&TaskTag {
                task_id,
                tag_id,
                created_at: now,
                updated_at: now,
                updated_by: self.user,
                deleted: false,
            })?;
        }
        Ok(())
    }

    fn mirror_assignments(
        &mut self,
        snapshot: &ProjectSnapshot,
        now: DateTime<Utc>,
    ) -> Result<(), AutomergeError> {
        let tasks: HashSet<TaskId> = snapshot.tasks.iter().map(|task| task.id).collect();
        let mut wanted: HashSet<(TaskId, UserId)> = snapshot.assignments.iter().copied().collect();
        for relation in read_collection(&self.tx, &TASK_ASSIGNMENTS)? {
            let task = TaskId::from(relation.task_id);
            let user = UserId::from(relation.user_id);
            if relation.deleted || wanted.remove(&(task, user)) {
                continue;
            }
            if tasks.contains(&task) {
                self.remove_task_assignment(&task, &user)?;
            }
        }
        for (task_id, user_id) in wanted {
            self.put_task_assignment(&TaskAssignment {
                task_id,
                user_id,
                created_at: now,
                updated_at: now,
                updated_by: self.user,
                deleted: false,
            })?;
        }
        Ok(())
    }

    fn mirror_recurrences(
        &mut self,
        snapshot: &ProjectSnapshot,
        now: DateTime<Utc>,
    ) -> Result<(), AutomergeError> {
        let tasks: HashSet<TaskId> = snapshot.tasks.iter().map(|task| task.id).collect();
        let mut wanted: HashMap<TaskId, RecurrenceRuleId> =
            snapshot.recurrences.iter().copied().collect();
        for relation in read_collection(&self.tx, &TASK_RECURRENCES)? {
            if relation.deleted {
                continue;
            }
            let task = TaskId::from(relation.task_id);
            let rule = RecurrenceRuleId::from(relation.recurrence_rule_id);
            match wanted.get(&task) {
                Some(wanted_rule) if *wanted_rule == rule => {
                    wanted.remove(&task);
                }
                // 下で置き換える
                Some(_) => {}
                None if tasks.contains(&task) => self.remove_task_recurrence(&task)?,
                None => {}
            }
        }
        for (task_id, recurrence_rule_id) in wanted {
            self.put_task_recurrence(&TaskRecurrence {
                task_id,
                recurrence_rule_id,
                created_at: now,
                updated_at: now,
                updated_by: self.user,
                deleted: false,
            })?;
        }
        Ok(())
    }

    /// プロフィールの文書を、SQLite にある `user` に合わせる。`None` は、SQLite から消えていること
    pub fn mirror_user(&mut self, id: &UserId, user: Option<&User>) -> Result<(), AutomergeError> {
        let mut existing = self.by_key(&USERS)?;
        let existing = existing.remove(&id.to_string());
        let Some(user) = user else {
            return self.remove(&USERS, id.to_string());
        };
        let mut wanted = user.clone();
        if let Some(existing) = existing {
            // 鍵の一覧は追記だけ。ほかの端末が足した項目を落とさない
            let mut keys = existing.signing_keys.clone();
            for key in wanted.signing_keys {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            wanted.signing_keys = keys;
            // 取り込みは、ハンドルが重なった②を SQLite でだけずらす（`folder_sync::rebuild`）
            if wanted.handle_id == format!("{}_{}", existing.handle_id, &id.to_string()[..8]) {
                wanted.handle_id = existing.handle_id.clone();
            }
            wanted.signing_root = existing.signing_root.clone().or(wanted.signing_root);
            if !differs(&existing, &wanted, &[])? {
                return Ok(());
            }
        }
        self.put(&USERS, id.to_string(), &wanted)
    }

    /// 個人設定の文書にあるタグのピン留めを、SQLite の `bookmarks` に合わせる
    ///
    /// `tags` は手元にあるタグ。手元に無いタグのピン留めは、まだプロジェクトを受け取っていないだけかも
    /// しれないので残す。
    pub fn mirror_tag_bookmarks(
        &mut self,
        bookmarks: &[TagBookmark],
        tags: &HashSet<(ProjectId, TagId)>,
    ) -> Result<(), AutomergeError> {
        use automerge::ReadDoc;

        let mut existing: HashMap<(ProjectId, TagId), TagBookmark> = HashMap::new();
        if let Some((value, obj)) = self.tx.get(ROOT, TAG_BOOKMARKS)? {
            let all: Option<HashMap<String, HashMap<String, Option<TagBookmark>>>> =
                serde_json::from_value(read_value(&self.tx, &value, &obj))?;
            existing.extend(
                all.unwrap_or_default()
                    .into_values()
                    .flat_map(HashMap::into_values)
                    .flatten()
                    .map(|bookmark| ((bookmark.project_id, bookmark.tag_id), bookmark)),
            );
        }
        for bookmark in bookmarks {
            let is_same = match existing.remove(&(bookmark.project_id, bookmark.tag_id)) {
                Some(existing) => !differs(&existing, bookmark, &[])?,
                None => false,
            };
            if !is_same {
                self.put_tag_bookmark(bookmark)?;
            }
        }
        for (project, tag) in existing.into_keys().filter(|key| tags.contains(key)) {
            self.remove_tag_bookmark(&project, &tag)?;
        }
        Ok(())
    }

    fn by_key<T: DeserializeOwned>(
        &self,
        collection: &Collection<T>,
    ) -> Result<HashMap<String, T>, AutomergeError> {
        Ok(read_collection(&self.tx, collection)?
            .into_iter()
            .map(|entity| (collection.key_of(&entity), entity))
            .collect())
    }
}

/// 書いた人と時刻、`ignored` を除いて、中身が違うか
fn differs(
    a: &impl Serialize,
    b: &impl Serialize,
    ignored: &[&str],
) -> Result<bool, AutomergeError> {
    let contents = |value: Json| match value {
        Json::Object(mut fields) => {
            fields.retain(|key, _| {
                !STAMPS.contains(&key.as_str()) && !ignored.contains(&key.as_str())
            });
            Json::Object(fields)
        }
        value => value,
    };
    Ok(contents(serde_json::to_value(a)?) != contents(serde_json::to_value(b)?))
}
