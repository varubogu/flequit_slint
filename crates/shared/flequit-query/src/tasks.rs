//! Which tasks a query looks at, and which it finds.

use std::collections::HashMap;

use flequit_model::models::task_projects::project::ProjectTree;
use flequit_model::models::task_projects::task::TaskTree;
use flequit_model::models::task_projects::task_list::TaskListTree;
use flequit_model::types::id_types::TagId;
use flequit_model::types::task_types::TaskStatus;

use crate::search::eval::{EvalContext, Prepared, SearchUnit, UnitText};
use crate::search::resolve::{ListEntry, NameIndex, ProjectEntry, UserEntry};
use crate::search::vocabulary::UnitStatus;

/// Tag names by id.
pub type TagNames = HashMap<TagId, String>;

/// The projects a query looks through, and the names its tags stand for.
#[derive(Debug, Clone, Copy)]
pub struct Library<'a> {
    pub projects: &'a [ProjectTree],
    pub tag_names: &'a TagNames,
}

/// What the names in a query can point at.
pub fn build_index(projects: &[ProjectTree], users: Vec<UserEntry>) -> NameIndex {
    let entries = projects
        .iter()
        .filter(|tree| !tree.deleted)
        .map(|tree| ProjectEntry {
            id: tree.id.as_str(),
            name: tree.name.clone(),
            color: tree.color.clone().unwrap_or_default(),
            list_count: tree
                .task_lists
                .iter()
                .filter(|list| !list.deleted && !list.is_archived)
                .count(),
            archived: tree.is_archived,
        })
        .collect();
    let lists = projects
        .iter()
        .filter(|tree| !tree.deleted)
        .flat_map(|tree| tree.task_lists.iter())
        .filter(|list| !list.deleted && !list.is_archived)
        .map(|list| ListEntry {
            id: list.id.as_str(),
            project_id: list.project_id.as_str(),
            name: list.name.clone(),
        })
        .collect();
    NameIndex::new(entries, lists, users)
}

/// The subtasks a task shows: deleted ones are gone from every view.
pub fn live_children(task: &TaskTree) -> impl Iterator<Item = &TaskTree> {
    task.sub_tasks.iter().filter(|child| !child.deleted)
}

/// Every live top-level task of `project`, with the list that owns it (`None`
/// for a task directly under the project).
pub fn live_tasks(
    project: &ProjectTree,
) -> impl Iterator<Item = (Option<&TaskListTree>, &TaskTree)> {
    let in_lists = project
        .task_lists
        .iter()
        .filter(|list| !list.deleted && !list.is_archived)
        .flat_map(|list| list.tasks.iter().map(move |task| (Some(list), task)));
    let own = project.tasks.iter().map(|task| (None, task));
    in_lists
        .chain(own)
        .filter(|(_, task)| !task.deleted && !task.is_archived)
}

/// Resolves a task's tag ids to names, dropping unknown ids.
pub fn tag_names_of<'a>(names: &'a TagNames, task: &TaskTree) -> Vec<&'a str> {
    task.tag_ids
        .iter()
        .filter_map(|id| names.get(id).map(String::as_str))
        .collect()
}

impl<'a> Library<'a> {
    /// The tasks a stored query finds, at any depth, each with its parent.
    ///
    /// Independent of what any window shows: archived projects never take part
    /// and completed tasks do unless the query says otherwise. `None` when the
    /// query cannot be read ([`Prepared::from_stored`]).
    pub fn find(
        &self,
        canonical: &str,
        index: &NameIndex,
        context: &EvalContext,
    ) -> Option<Vec<(&'a TaskTree, Option<&'a TaskTree>)>> {
        let query = Prepared::from_stored(canonical, index)?;
        let mut found = Vec::new();
        for project in self.projects {
            if project.deleted || project.is_archived {
                continue;
            }
            for (list, task) in live_tasks(project) {
                let row = Row::new(self.tag_names, project, list, task);
                let matches = row.evaluate(&query, context);
                found.extend(
                    row.nodes
                        .iter()
                        .zip(matches)
                        .filter(|(_, matched)| *matched)
                        .map(|(node, _)| (node.task, node.ancestors.last().copied())),
                );
            }
        }
        Some(found)
    }
}

fn unit_status(status: &TaskStatus) -> UnitStatus {
    match status {
        TaskStatus::NotStarted => UnitStatus::NotStarted,
        TaskStatus::InProgress => UnitStatus::InProgress,
        TaskStatus::Waiting => UnitStatus::Waiting,
        TaskStatus::Completed => UnitStatus::Completed,
        TaskStatus::Cancelled => UnitStatus::Cancelled,
    }
}

/// One task of a [`Row`], with the owned values its search unit borrows.
pub struct Node<'a> {
    pub task: &'a TaskTree,
    /// The tasks above it, top-level first.
    pub ancestors: Vec<&'a TaskTree>,
    ancestor_texts: Vec<UnitText<'a>>,
    /// Its own tags and those of every task above it.
    pub tags: Vec<&'a str>,
    assignees: Vec<String>,
    /// Indexes of its live subtasks in [`Row::nodes`].
    pub children: Vec<usize>,
}

/// A top-level task and every live task below it, in display order.
pub struct Row<'a> {
    project_id: String,
    /// Empty when the task is directly under the project.
    pub list_id: String,
    /// The top-level task first, then each subtask after its parent.
    pub nodes: Vec<Node<'a>>,
    /// Titles and notes of every subtask, for the top-level task's `@subtask:`.
    descendant_texts: Vec<UnitText<'a>>,
}

impl<'a> Row<'a> {
    pub fn new(
        tag_names: &'a TagNames,
        project: &'a ProjectTree,
        list: Option<&'a TaskListTree>,
        task: &'a TaskTree,
    ) -> Self {
        let mut row = Self {
            project_id: project.id.as_str(),
            list_id: list.map(|list| list.id.as_str()).unwrap_or_default(),
            nodes: Vec::new(),
            descendant_texts: Vec::new(),
        };
        row.push(tag_names, task, Vec::new(), &[]);
        row.descendant_texts = row.nodes[1..]
            .iter()
            .map(|node| UnitText {
                title: &node.task.title,
                notes: node.task.description.as_deref(),
            })
            .collect();
        row
    }

    fn push(
        &mut self,
        tag_names: &'a TagNames,
        task: &'a TaskTree,
        ancestors: Vec<&'a TaskTree>,
        inherited_tags: &[&'a str],
    ) -> usize {
        let mut tags = tag_names_of(tag_names, task);
        tags.extend(inherited_tags.iter().copied());
        let index = self.nodes.len();
        self.nodes.push(Node {
            task,
            ancestor_texts: ancestors
                .iter()
                .map(|ancestor| UnitText {
                    title: &ancestor.title,
                    notes: ancestor.description.as_deref(),
                })
                .collect(),
            ancestors: ancestors.clone(),
            tags: tags.clone(),
            assignees: task
                .assigned_user_ids
                .iter()
                .map(|id| id.as_str())
                .collect(),
            children: Vec::new(),
        });
        let mut below = ancestors;
        below.push(task);
        for child in live_children(task) {
            let child_index = self.push(tag_names, child, below.clone(), &tags);
            self.nodes[index].children.push(child_index);
        }
        index
    }

    fn unit(&self, index: usize) -> SearchUnit<'_> {
        let node = &self.nodes[index];
        SearchUnit {
            project_id: &self.project_id,
            list_id: &self.list_id,
            title: &node.task.title,
            notes: node.task.description.as_deref(),
            ancestors: &node.ancestor_texts,
            descendants: if index == 0 {
                &self.descendant_texts
            } else {
                &[]
            },
            due: node.task.plan_end_date.as_ref(),
            status: unit_status(&node.task.status),
            assignees: &node.assignees,
            tags: &node.tags,
        }
    }

    /// Whether each task of the row matches, by position in [`Self::nodes`].
    pub fn evaluate(&self, query: &Prepared, context: &EvalContext) -> Vec<bool> {
        (0..self.nodes.len())
            .map(|index| query.matches(&self.unit(index), context))
            .collect()
    }
}
