//! The kanban view's columns.
//!
//! A column holds positions in `AppState.tasks` rather than copies of the
//! rows, so the single-row edits that keep the list current reach the cards
//! too. Only a change of status moves a card, and that republishes the
//! columns from the rows as they now are.

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::bindings::{AppState, AppWindow, BoardColumn, TaskStatus, TaskView};

/// The columns, left to right.
pub(super) const COLUMNS: [TaskStatus; 5] = [
    TaskStatus::NotStarted,
    TaskStatus::InProgress,
    TaskStatus::Waiting,
    TaskStatus::Completed,
    TaskStatus::Cancelled,
];

/// Where a task of `status` sits on the board.
pub(super) fn column_of(status: TaskStatus) -> usize {
    COLUMNS
        .iter()
        .position(|column| *column == status)
        .unwrap_or(0)
}

/// Whether a column starts folded. Cancelled tasks are rarely looked at again.
fn folded_by_default(status: TaskStatus) -> bool {
    status == TaskStatus::Cancelled
}

/// The rows of each column, in the order the list has them.
pub(super) fn group_rows(statuses: impl IntoIterator<Item = TaskStatus>) -> [Vec<i32>; 5] {
    let mut columns: [Vec<i32>; 5] = Default::default();
    for (row, status) in statuses.into_iter().enumerate() {
        let Ok(row) = i32::try_from(row) else { break };
        columns[column_of(status)].push(row);
    }
    columns
}

/// Rebuilds the columns from `AppState.tasks`.
///
/// The column rows are updated in place once they exist, so the columns and
/// their scroll positions survive; whether each is folded carries over.
pub(super) fn publish(window: &AppWindow) {
    let app_state = window.global::<AppState>();
    let grouped = group_rows(app_state.get_tasks().iter().map(|task| task.status));
    let current = app_state.get_board_columns();

    if current.row_count() == COLUMNS.len() {
        for (index, rows) in grouped.into_iter().enumerate() {
            let Some(mut column) = current.row_data(index) else {
                continue;
            };
            column.rows = ModelRc::new(VecModel::from(rows));
            current.set_row_data(index, column);
        }
        return;
    }

    let columns: Vec<BoardColumn> = COLUMNS
        .iter()
        .zip(grouped)
        .map(|(status, rows)| BoardColumn {
            status: *status,
            rows: ModelRc::new(VecModel::from(rows)),
            collapsed: folded_by_default(*status),
        })
        .collect();
    app_state.set_board_columns(ModelRc::new(VecModel::from(columns)));
}

/// Republishes the columns when the board is showing; a no-op otherwise.
pub(super) fn publish_if_shown(window: &AppWindow) {
    if window.global::<AppState>().get_task_view() == TaskView::Kanban {
        publish(window);
    }
}

/// Opens or folds the column at `index`.
pub(super) fn toggle_column(window: &AppWindow, index: i32) {
    let columns = window.global::<AppState>().get_board_columns();
    let Ok(index) = usize::try_from(index) else {
        return;
    };
    let Some(mut column) = columns.row_data(index) else {
        return;
    };
    column.collapsed = !column.collapsed;
    columns.set_row_data(index, column);
}

/// The rows in the order the keyboard walks them: down each open column,
/// left to right. `None` when the board is not showing.
pub(super) fn walk_order(window: &AppWindow) -> Option<Vec<usize>> {
    let app_state = window.global::<AppState>();
    if app_state.get_task_view() != TaskView::Kanban {
        return None;
    }
    let order = app_state
        .get_board_columns()
        .iter()
        .filter(|column| !column.collapsed)
        .flat_map(|column| column.rows.iter().collect::<Vec<_>>())
        .filter_map(|row| usize::try_from(row).ok())
        .collect();
    Some(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_fall_into_their_status_column_in_list_order() {
        let columns = group_rows([
            TaskStatus::Completed,
            TaskStatus::NotStarted,
            TaskStatus::Waiting,
            TaskStatus::NotStarted,
            TaskStatus::Cancelled,
            TaskStatus::InProgress,
        ]);

        assert_eq!(columns[0], [1, 3]);
        assert_eq!(columns[1], [5]);
        assert_eq!(columns[2], [2]);
        assert_eq!(columns[3], [0]);
        assert_eq!(columns[4], [4]);
    }

    #[test]
    fn columns_follow_the_status_order() {
        for (index, status) in COLUMNS.iter().enumerate() {
            assert_eq!(column_of(*status), index);
        }
    }

    #[test]
    fn only_the_cancelled_column_starts_folded() {
        let folded: Vec<TaskStatus> = COLUMNS
            .into_iter()
            .filter(|status| folded_by_default(*status))
            .collect();

        assert_eq!(folded, [TaskStatus::Cancelled]);
    }
}
