//! Building the tree of a project's tasks from the flat records it is stored as.
//!
//! Tasks are stored flat per project; `parent_task_id` says who the parent is, and
//! only the `list_id` of a root task says which list it belongs to.
//!
//! A tree always comes out, whatever the data holds: a task whose parent is missing,
//! and a task whose ancestors lead back to itself, count as roots. The stored data is
//! left as it is.

use std::collections::{HashMap, HashSet};

use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::models::task_projects::task::{Task, TaskTree};
use flequit_model::models::task_projects::task_list::{TaskList, TaskListTree};
use flequit_model::types::id_types::{TaskId, TaskListId};

/// The tasks of one project, as trees
#[derive(Debug, Clone, Default)]
pub struct ProjectTasks {
    /// The task lists in display order, each with its root tasks
    pub task_lists: Vec<TaskListTree>,
    /// Root tasks in no list, directly under the project
    pub tasks: Vec<TaskTree>,
}

/// A `TaskTree` without children. `recurrence_rule` is the one related to the task
pub fn to_tree(task: Task, recurrence_rule: Option<RecurrenceRule>) -> TaskTree {
    TaskTree {
        id: task.id,
        project_id: task.project_id,
        list_id: task.list_id,
        parent_task_id: task.parent_task_id,
        title: task.title,
        description: task.description,
        status: task.status,
        priority: task.priority,
        plan_start_date: task.plan_start_date,
        plan_end_date: task.plan_end_date,
        do_start_date: task.do_start_date,
        do_end_date: task.do_end_date,
        series_id: task.series_id,
        is_habit: task.is_habit,
        is_range_date: task.is_range_date,
        recurrence_rule: recurrence_rule.or(task.recurrence_rule),
        reminders: task.reminders,
        assigned_user_ids: task.assigned_user_ids,
        order_index: task.order_index,
        is_archived: task.is_archived,
        created_at: task.created_at,
        updated_at: task.updated_at,
        deleted: task.deleted,
        updated_by: task.updated_by,
        sub_tasks: Vec::new(),
        tag_ids: task.tag_ids,
    }
}

/// Builds the trees. `sub_tasks` of `tasks` has to be empty; siblings come in display order
pub fn assemble(task_lists: Vec<TaskList>, tasks: Vec<TaskTree>) -> ProjectTasks {
    let parent_of = usable_parents(&tasks);
    let promoted = cycle_breakers(&parent_of);

    let mut children: HashMap<TaskId, Vec<TaskTree>> = HashMap::new();
    let mut roots = Vec::new();
    for task in tasks {
        let parent = parent_of
            .get(&task.id)
            .copied()
            .filter(|_| !promoted.contains(&task.id));
        match parent {
            Some(parent) => children.entry(parent).or_default().push(task),
            None => roots.push(task),
        }
    }

    let mut roots: Vec<TaskTree> = roots
        .into_iter()
        .map(|root| attach_children(root, &mut children))
        .collect();
    sort_siblings(&mut roots);

    let list_ids: HashSet<TaskListId> = task_lists.iter().map(|list| list.id).collect();
    let mut by_list: HashMap<TaskListId, Vec<TaskTree>> = HashMap::new();
    let mut unlisted = Vec::new();
    for root in roots {
        // A child that became a root has no `list_id` and goes under the project
        match root.list_id.filter(|id| list_ids.contains(id)) {
            Some(list_id) => by_list.entry(list_id).or_default().push(root),
            None => unlisted.push(root),
        }
    }

    let task_lists = task_lists
        .into_iter()
        .map(|list| TaskListTree {
            tasks: by_list.remove(&list.id).unwrap_or_default(),
            id: list.id,
            project_id: list.project_id,
            name: list.name,
            description: list.description,
            color: list.color,
            order_index: list.order_index,
            is_archived: list.is_archived,
            created_at: list.created_at,
            updated_at: list.updated_at,
            deleted: list.deleted,
            updated_by: list.updated_by,
        })
        .collect();

    ProjectTasks {
        task_lists,
        tasks: unlisted,
    }
}

/// The parents that can be used: in the same project, and not the task itself
fn usable_parents(tasks: &[TaskTree]) -> HashMap<TaskId, TaskId> {
    let ids: HashSet<TaskId> = tasks.iter().map(|task| task.id).collect();
    tasks
        .iter()
        .filter_map(|task| {
            task.parent_task_id
                .filter(|parent| *parent != task.id && ids.contains(parent))
                .map(|parent| (task.id, parent))
        })
        .collect()
}

/// One task per cycle of parents to become a root: the one with the lowest id, so
/// that the order of the search does not matter
fn cycle_breakers(parent_of: &HashMap<TaskId, TaskId>) -> HashSet<TaskId> {
    #[derive(Clone, Copy, PartialEq)]
    enum Visit {
        OnPath,
        Done,
    }

    let mut visits: HashMap<TaskId, Visit> = HashMap::new();
    let mut breakers = HashSet::new();
    for &start in parent_of.keys() {
        let mut path = Vec::new();
        let mut current = Some(start);
        while let Some(id) = current {
            match visits.get(&id) {
                Some(Visit::Done) => break,
                Some(Visit::OnPath) => {
                    if let Some(at) = path.iter().position(|seen| *seen == id)
                        && let Some(lowest) = path[at..].iter().min()
                    {
                        breakers.insert(*lowest);
                    }
                    break;
                }
                None => {}
            }
            visits.insert(id, Visit::OnPath);
            path.push(id);
            current = parent_of.get(&id).copied();
        }
        for id in path {
            visits.insert(id, Visit::Done);
        }
    }
    breakers
}

fn attach_children(mut task: TaskTree, children: &mut HashMap<TaskId, Vec<TaskTree>>) -> TaskTree {
    let mut own = children.remove(&task.id).unwrap_or_default();
    sort_siblings(&mut own);
    task.sub_tasks = own
        .into_iter()
        .map(|child| attach_children(child, children))
        .collect();
    task
}

/// By display order, then by creation, then by id
fn sort_siblings(tasks: &mut [TaskTree]) {
    tasks.sort_by(|a, b| {
        a.order_index
            .cmp(&b.order_index)
            .then(a.created_at.cmp(&b.created_at))
            .then(a.id.cmp(&b.id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use flequit_model::types::id_types::{ProjectId, UserId};
    use flequit_model::types::task_types::TaskStatus;

    fn list(project_id: ProjectId, order_index: i32) -> TaskList {
        let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        TaskList {
            id: TaskListId::new(),
            project_id,
            name: format!("list {order_index}"),
            description: None,
            color: None,
            order_index,
            is_archived: false,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: UserId::new(),
        }
    }

    fn task(
        project_id: ProjectId,
        list_id: Option<TaskListId>,
        parent_task_id: Option<TaskId>,
        order_index: i32,
    ) -> TaskTree {
        let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        TaskTree {
            id: TaskId::new(),
            project_id,
            list_id,
            parent_task_id,
            title: format!("task {order_index}"),
            description: None,
            status: TaskStatus::NotStarted,
            priority: 0,
            plan_start_date: None,
            plan_end_date: None,
            do_start_date: None,
            do_end_date: None,
            series_id: None,
            is_habit: false,
            is_range_date: None,
            recurrence_rule: None,
            reminders: Vec::new(),
            assigned_user_ids: Vec::new(),
            order_index,
            is_archived: false,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: UserId::new(),
            sub_tasks: Vec::new(),
            tag_ids: Vec::new(),
        }
    }

    #[test]
    fn roots_go_to_their_list_or_to_the_project() {
        let project = ProjectId::new();
        let inbox = list(project, 0);
        let in_list = task(project, Some(inbox.id), None, 0);
        let unlisted = task(project, None, None, 0);
        let (in_list_id, unlisted_id) = (in_list.id, unlisted.id);

        let assembled = assemble(vec![inbox], vec![in_list, unlisted]);

        assert_eq!(assembled.task_lists[0].tasks.len(), 1);
        assert_eq!(assembled.task_lists[0].tasks[0].id, in_list_id);
        assert_eq!(assembled.tasks.len(), 1);
        assert_eq!(assembled.tasks[0].id, unlisted_id);
    }

    #[test]
    fn children_nest_to_any_depth_in_stored_order() {
        let project = ProjectId::new();
        let root = task(project, None, None, 0);
        let child = task(project, None, Some(root.id), 0);
        let grandchild_late = task(project, None, Some(child.id), 2);
        let grandchild_early = task(project, None, Some(child.id), 1);
        let (child_id, early, late) = (child.id, grandchild_early.id, grandchild_late.id);

        let assembled = assemble(
            Vec::new(),
            vec![grandchild_late, child, root, grandchild_early],
        );

        assert_eq!(assembled.tasks.len(), 1);
        let child = &assembled.tasks[0].sub_tasks[0];
        assert_eq!(child.id, child_id);
        let order: Vec<TaskId> = child.sub_tasks.iter().map(|task| task.id).collect();
        assert_eq!(order, vec![early, late]);
    }

    #[test]
    fn a_child_whose_parent_is_missing_becomes_a_root_of_the_project() {
        let project = ProjectId::new();
        let orphan = task(project, None, Some(TaskId::new()), 0);
        let orphan_id = orphan.id;

        let assembled = assemble(Vec::new(), vec![orphan]);

        assert_eq!(assembled.tasks.len(), 1);
        assert_eq!(assembled.tasks[0].id, orphan_id);
    }

    #[test]
    fn a_root_naming_an_unknown_list_stays_in_the_project() {
        let project = ProjectId::new();
        let lost = task(project, Some(TaskListId::new()), None, 0);

        let assembled = assemble(Vec::new(), vec![lost]);

        assert_eq!(assembled.tasks.len(), 1);
    }

    #[test]
    fn a_cycle_is_broken_at_its_lowest_id_and_nothing_is_lost() {
        let project = ProjectId::new();
        let mut a = task(project, None, None, 0);
        let mut b = task(project, None, None, 1);
        let mut c = task(project, None, None, 2);
        a.parent_task_id = Some(c.id);
        b.parent_task_id = Some(a.id);
        c.parent_task_id = Some(b.id);
        let lowest = [a.id, b.id, c.id].into_iter().min().unwrap();

        let assembled = assemble(Vec::new(), vec![a, b, c]);

        assert_eq!(assembled.tasks.len(), 1);
        let root = &assembled.tasks[0];
        assert_eq!(root.id, lowest);
        assert_eq!(root.walk().count(), 3);
    }

    #[test]
    fn a_task_naming_itself_as_parent_is_a_root() {
        let project = ProjectId::new();
        let mut selfish = task(project, None, None, 0);
        selfish.parent_task_id = Some(selfish.id);

        let assembled = assemble(Vec::new(), vec![selfish]);

        assert_eq!(assembled.tasks.len(), 1);
    }
}
