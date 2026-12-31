//! 受け取った文書の中身。ゴミ箱のものも持つ

use std::collections::{BTreeMap, BTreeSet};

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
use flequit_model::types::id_types::{
    MemberId, RecurrenceRuleId, TagId, TaskId, TaskListId, UserId,
};
use flequit_model::types::project_types::MemberRole;
use flequit_web_api::{ProjectContents, ProjectEdit};

#[derive(Debug, Clone)]
pub struct ProjectData {
    pub project: Project,
    pub members: Vec<Member>,
    pub task_lists: BTreeMap<TaskListId, TaskList>,
    pub tags: BTreeMap<TagId, Tag>,
    pub tasks: BTreeMap<TaskId, Task>,
    pub rules: BTreeMap<RecurrenceRuleId, RecurrenceRule>,
    pub task_tags: BTreeMap<(TaskId, TagId), TaskTag>,
    pub assignments: BTreeMap<(TaskId, UserId), TaskAssignment>,
    pub recurrences: BTreeMap<TaskId, TaskRecurrence>,
}

impl From<ProjectContents> for ProjectData {
    fn from(contents: ProjectContents) -> Self {
        fn by<K: Ord, V>(entities: Vec<V>, key: impl Fn(&V) -> K) -> BTreeMap<K, V> {
            entities.into_iter().map(|one| (key(&one), one)).collect()
        }
        Self {
            project: contents.project,
            members: contents.members,
            task_lists: by(contents.task_lists, |list| list.id),
            tags: by(contents.tags, |tag| tag.id),
            tasks: by(contents.tasks, |task| task.id),
            rules: by(contents.recurrence_rules, |rule| rule.id),
            task_tags: by(contents.task_tags, |one| (one.task_id, one.tag_id)),
            assignments: by(contents.task_assignments, |one| (one.task_id, one.user_id)),
            recurrences: by(contents.task_recurrences, |one| one.task_id),
        }
    }
}

impl ProjectData {
    pub fn new(project: Project) -> Self {
        Self {
            project,
            members: Vec::new(),
            task_lists: BTreeMap::new(),
            tags: BTreeMap::new(),
            tasks: BTreeMap::new(),
            rules: BTreeMap::new(),
            task_tags: BTreeMap::new(),
            assignments: BTreeMap::new(),
            recurrences: BTreeMap::new(),
        }
    }

    pub fn role_of(&self, user: UserId) -> Option<MemberRole> {
        if self.project.owner_id == Some(user) {
            return Some(MemberRole::Owner);
        }
        let mut members = self.members.iter().filter(|member| !member.deleted);
        members
            .find(|member| member.user_id == user)
            .map(|member| member.role)
    }

    pub fn is_live_task(&self, id: TaskId) -> bool {
        self.tasks.get(&id).is_some_and(|task| !task.deleted)
    }

    pub fn is_live_tag(&self, id: TagId) -> bool {
        self.tags.get(&id).is_some_and(|tag| !tag.deleted)
    }

    /// タグの関連のうち、使われているもの。タスクやタグがゴミ箱にある間は数えない
    pub fn live_task_tags(&self) -> impl Iterator<Item = &TaskTag> {
        self.task_tags.values().filter(|one| {
            !one.deleted && self.is_live_task(one.task_id) && self.is_live_tag(one.tag_id)
        })
    }

    pub fn live_assignments(&self) -> impl Iterator<Item = &TaskAssignment> {
        self.assignments
            .values()
            .filter(|one| !one.deleted && self.is_live_task(one.task_id))
    }

    pub fn live_recurrences(&self) -> impl Iterator<Item = &TaskRecurrence> {
        self.recurrences
            .values()
            .filter(|one| !one.deleted && self.is_live_task(one.task_id))
    }

    /// `task` の、条件に合う子孫。`task` を含まない
    pub fn descendants(&self, task: TaskId, accept: impl Fn(&Task) -> bool) -> Vec<TaskId> {
        let mut children: BTreeMap<TaskId, Vec<TaskId>> = BTreeMap::new();
        for child in self.tasks.values().filter(|child| accept(child)) {
            if let Some(parent) = child.parent_task_id {
                children.entry(parent).or_default().push(child.id);
            }
        }
        // 壊れたデータで親子が輪になっていても、同じタスクは 1 度しかたどらない
        let mut seen = BTreeSet::from([task]);
        let mut found = vec![task];
        let mut next = 0;
        while let Some(parent) = found.get(next).copied() {
            next += 1;
            for child in children.get(&parent).into_iter().flatten() {
                if seen.insert(*child) {
                    found.push(*child);
                }
            }
        }
        found.split_off(1)
    }

    /// サーバが文書に書くのと同じことを、手元でする
    pub fn apply(&mut self, edit: &ProjectEdit, me: UserId, now: DateTime<Utc>) {
        match edit.clone() {
            ProjectEdit::PutProject(project) => self.project = *project,
            ProjectEdit::PutTaskList(list) => {
                self.task_lists.insert(list.id, *list);
            }
            ProjectEdit::RemoveTaskList(id) => {
                self.task_lists.remove(&id);
            }
            ProjectEdit::PutTag(tag) => {
                self.tags.insert(tag.id, *tag);
            }
            ProjectEdit::RemoveTag(id) => {
                self.tags.remove(&id);
            }
            ProjectEdit::PutTask(task) => {
                self.tasks.insert(task.id, *task);
            }
            ProjectEdit::RemoveTask(id) => {
                self.tasks.remove(&id);
            }
            ProjectEdit::PutRecurrenceRule(rule) => {
                self.rules.insert(rule.id, *rule);
            }
            ProjectEdit::RemoveRecurrenceRule(id) => {
                self.rules.remove(&id);
            }
            ProjectEdit::PutTaskTag(one) => {
                self.task_tags.insert((one.task_id, one.tag_id), *one);
            }
            ProjectEdit::RemoveTaskTag { task_id, tag_id } => {
                self.task_tags.remove(&(task_id, tag_id));
            }
            ProjectEdit::PutTaskAssignment(one) => {
                self.assignments.insert((one.task_id, one.user_id), *one);
            }
            ProjectEdit::RemoveTaskAssignment { task_id, user_id } => {
                self.assignments.remove(&(task_id, user_id));
            }
            ProjectEdit::PutTaskRecurrence(one) => {
                self.recurrences.insert(one.task_id, *one);
            }
            ProjectEdit::RemoveTaskRecurrence { task_id } => {
                self.recurrences.remove(&task_id);
            }
            ProjectEdit::PutMember { user_id, role, .. } => {
                let joined_at = self
                    .members
                    .iter()
                    .find(|member| member.user_id == user_id)
                    .map_or(now, |member| member.joined_at);
                self.members.retain(|member| member.user_id != user_id);
                self.members.push(Member {
                    id: MemberId::new(),
                    user_id,
                    role,
                    joined_at,
                    updated_at: now,
                    deleted: false,
                    updated_by: me,
                });
            }
            ProjectEdit::RemoveMember { user_id } => {
                self.members.retain(|member| member.user_id != user_id);
            }
        }
    }
}
