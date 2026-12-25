//! Publishing the sidebar's projects and pinned tags.
//!
//! Replacing a model makes Slint drop every row element, and the keyboard focus
//! with it. Applying a filter republishes the tags, and a background sync the
//! projects, so rows that are still the same items are updated in place.

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::bindings::{AppState, AppWindow, BookmarkedTagItem, ProjectItem};

/// The caller recomputes the highlight afterwards; until then the shown one
/// is kept.
pub(super) fn publish_projects(window: &AppWindow, items: Vec<ProjectItem>) {
    let app_state = window.global::<AppState>();
    if let Some(model) = updated_projects(&app_state.get_projects(), items) {
        app_state.set_projects(model);
    }
}

/// See [`publish_projects`] about the highlight.
pub(super) fn publish_bookmarked_tags(window: &AppWindow, items: Vec<BookmarkedTagItem>) {
    let app_state = window.global::<AppState>();
    if let Some(model) = updated_tags(&app_state.get_bookmarked_tags(), items) {
        app_state.set_bookmarked_tags(model);
    }
}

fn updated_projects(
    shown: &ModelRc<ProjectItem>,
    items: Vec<ProjectItem>,
) -> Option<ModelRc<ProjectItem>> {
    update_rows(
        shown,
        items,
        |old, new| old.id == new.id,
        |old, new| {
            new.highlight = old.highlight;
            let lists = std::mem::take(&mut new.task_lists).iter().collect();
            new.task_lists = update_rows(
                &old.task_lists,
                lists,
                |old, new| old.id == new.id,
                |old, new| new.highlight = old.highlight,
            )
            .unwrap_or_else(|| old.task_lists.clone());
        },
    )
}

fn updated_tags(
    shown: &ModelRc<BookmarkedTagItem>,
    items: Vec<BookmarkedTagItem>,
) -> Option<ModelRc<BookmarkedTagItem>> {
    update_rows(
        shown,
        items,
        |old, new| old.id == new.id && old.project_id == new.project_id,
        |old, new| new.highlight = old.highlight,
    )
}

/// Writes `items` into `shown` when both list the same items in the same
/// order, after `carry_over` has kept what the shown row knows. Otherwise
/// returns the model to show instead.
fn update_rows<T: Clone + PartialEq + 'static>(
    shown: &ModelRc<T>,
    items: Vec<T>,
    same_item: impl Fn(&T, &T) -> bool,
    carry_over: impl Fn(&T, &mut T),
) -> Option<ModelRc<T>> {
    let unchanged = shown.row_count() == items.len()
        && shown
            .iter()
            .zip(&items)
            .all(|(old, new)| same_item(&old, new));
    if !unchanged {
        return Some(ModelRc::new(VecModel::from(items)));
    }
    for (index, mut item) in items.into_iter().enumerate() {
        let Some(old) = shown.row_data(index) else {
            continue;
        };
        carry_over(&old, &mut item);
        if old != item {
            shown.set_row_data(index, item);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bindings::{FilterHighlight, TaskListItem};

    fn list(id: &str, task_count: i32) -> TaskListItem {
        TaskListItem {
            id: id.into(),
            task_count,
            ..Default::default()
        }
    }

    fn project(id: &str, name: &str, lists: Vec<TaskListItem>) -> ProjectItem {
        ProjectItem {
            id: id.into(),
            name: name.into(),
            task_lists: ModelRc::new(VecModel::from(lists)),
            ..Default::default()
        }
    }

    fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
        ModelRc::new(VecModel::from(items))
    }

    #[test]
    fn the_same_projects_are_updated_in_place() {
        let mut first = project("p1", "Old", vec![list("l1", 1)]);
        first.highlight = FilterHighlight::Strong;
        let lists = first.task_lists.clone();
        let shown = model(vec![first]);

        let replaced = updated_projects(&shown, vec![project("p1", "New", vec![list("l1", 2)])]);

        assert!(replaced.is_none());
        let row = shown.row_data(0).unwrap();
        assert_eq!(row.name, "New");
        assert_eq!(row.highlight, FilterHighlight::Strong);
        assert!(row.task_lists == lists, "the list rows must survive too");
        assert_eq!(lists.row_data(0).unwrap().task_count, 2);
    }

    #[test]
    fn an_added_list_replaces_only_the_lists_of_its_project() {
        let shown = model(vec![project("p1", "Work", vec![list("l1", 0)])]);

        let next = vec![project("p1", "Work", vec![list("l1", 0), list("l2", 0)])];

        assert!(updated_projects(&shown, next).is_none());
        assert_eq!(shown.row_data(0).unwrap().task_lists.row_count(), 2);
    }

    #[test]
    fn added_removed_or_reordered_projects_replace_the_model() {
        let project = |id| project(id, id, Vec::new());
        let shown = model(vec![project("p1"), project("p2")]);

        for ids in [vec!["p1"], vec!["p2", "p1"], vec!["p1", "p2", "p3"]] {
            let next = ids.iter().copied().map(project).collect();
            let replaced = updated_projects(&shown, next).expect("the rows differ");
            let shown_ids: Vec<_> = replaced.iter().map(|item| item.id).collect();
            assert_eq!(shown_ids, ids);
        }
    }

    #[test]
    fn tags_of_different_projects_are_different_rows() {
        let tag = |project: &str, name: &str| BookmarkedTagItem {
            id: "t1".into(),
            project_id: project.into(),
            name: name.into(),
            ..Default::default()
        };
        let shown = model(vec![tag("p1", "old")]);

        assert!(updated_tags(&shown, vec![tag("p1", "new")]).is_none());
        assert_eq!(shown.row_data(0).unwrap().name, "new");
        assert!(updated_tags(&shown, vec![tag("p2", "new")]).is_some());
    }
}
