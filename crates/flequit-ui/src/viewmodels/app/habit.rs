//! The habit view: a week of every habit, and ticking its days.
//!
//! What a day looks like is worked out in `viewmodels::habit`; this module
//! feeds it the habits the search lists, publishes the rows, and turns a press
//! on a day into the task operation it stands for
//! (`docs/ja/develop/design/ui/page/main/habit.md`).

use std::sync::{Arc, Mutex};

use chrono::{DateTime, NaiveDate, Utc};
use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::task_facades;
use flequit_model::models::task_projects::project::ProjectTree;
use flequit_model::models::task_projects::task::{PartialTask, Task, TaskTree};
use flequit_model::types::id_types::TaskId;
use flequit_model::types::task_types::TaskStatus as DomainStatus;
use flequit_platform::Platform;
use flequit_platform::runtime::Handle;
use flequit_types::errors::service_error::ServiceError;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use super::schedule::{self, Marks};
use super::{
    SharedState, TaskRowSnapshot, display_settings, next_sibling_index, query, reload_projects,
    report_error, set_task_completed, spawn_task_patch, successor_is_untouched, sync_selected_task,
    task_row, update_task_row,
};
use crate::UiError;
use crate::adapters::datetime::DisplayTimezone;
use crate::bindings::{Actions, AppState, AppWindow, HabitCell, HabitMark, HabitRow, TaskView};
use crate::viewmodels::habit::{HabitDays, Mark, is_tracked, past_record};
use crate::viewmodels::schedule::Period;

/// Registers the habit option and the days of the habit view.
pub(super) fn bind<R>(
    window: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    repositories: &Arc<R>,
    platform: &Arc<dyn Platform>,
    runtime: &Handle,
    timezone: DisplayTimezone,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let actions = window.global::<Actions>();

    {
        let weak = window.as_weak();
        let state = Arc::clone(state);
        let repositories = Arc::clone(repositories);
        let runtime = runtime.clone();
        actions.on_set_task_habit(move |task_id, is_habit| {
            let Some(window) = weak.upgrade() else { return };
            let Some(before) = task_row(&window, &task_id) else {
                return;
            };
            if before.is_habit == is_habit {
                return;
            }
            let snapshot = TaskRowSnapshot::capture(&before);
            update_task_row(&window, &task_id, |item| item.is_habit = is_habit);
            sync_selected_task(&window, &task_id);
            let patch = PartialTask {
                is_habit: Some(is_habit),
                ..Default::default()
            };
            spawn_task_patch(
                &weak,
                &state,
                &repositories,
                &runtime,
                task_id.to_string(),
                patch,
                snapshot,
            );
        });
    }

    let weak = window.as_weak();
    let state = Arc::clone(state);
    let repositories = Arc::clone(repositories);
    let platform = Arc::clone(platform);
    let runtime = runtime.clone();
    actions.on_toggle_habit_day(move |task_id, year, month, day| {
        let Some(window) = weak.upgrade() else { return };
        let Some(day) = date(year, month, day) else {
            return;
        };
        let display = display_settings(&window, timezone);
        let planned = plan_toggle(
            &state.lock().expect("shared state poisoned"),
            &task_id,
            day,
            display.timezone,
            Utc::now(),
        );
        let Some((before, step)) = planned else {
            return;
        };
        // The cell shows a press at once, the cached tree only once it is
        // stored. While the two differ the last press is still on its way.
        if shown_mark(&window, &task_id, day) != Some(to_mark(before)) {
            return;
        }

        let (occurrence, completed) = match step {
            Step::Complete(id) => (id, true),
            Step::Reopen(id) => (id, false),
            // Hidden at once, with a toast to undo it, like any other task.
            Step::Delete(id) => {
                window
                    .global::<Actions>()
                    .invoke_delete_task(id.as_str().into());
                return;
            }
            Step::Add(record) => {
                show_mark(&window, &task_id, day, true);
                spawn_add(&weak, &state, &repositories, &runtime, timezone, *record);
                return;
            }
        };
        let occurrence = SharedString::from(occurrence.as_str());
        // A completed occurrence need not have a row: the search may list open
        // tasks only.
        let row = task_row(&window, &occurrence).or_else(|| {
            let state = state.lock().expect("shared state poisoned");
            query::task_item_from_tree(&state, &occurrence, &display)
        });
        let Some(row) = row else { return };
        show_mark(&window, &task_id, day, completed);
        set_task_completed(
            &window,
            &state,
            &repositories,
            &platform,
            &runtime,
            timezone,
            &row,
            completed,
        );
    });
}

/// What pressing a day does.
#[derive(Debug)]
enum Step {
    /// Completes the open occurrence, which makes the next one.
    Complete(TaskId),
    /// Takes a completion back, and the next occurrence with it.
    Reopen(TaskId),
    /// Adds an occurrence already completed on a past day.
    Add(Box<Task>),
    /// Removes the occurrence completed on the day.
    Delete(TaskId),
}

/// Works out what pressing `day` of a habit does, and how the day stands now.
/// `None` for a day still ahead, or when there is nothing left to complete.
fn plan_toggle(
    state: &SharedState,
    task_id: &str,
    day: NaiveDate,
    timezone: DisplayTimezone,
    now: DateTime<Utc>,
) -> Option<(Mark, Step)> {
    let today = schedule::day_of(now, timezone);
    if day > today {
        return None;
    }
    let (project, habit) = state.task_with_project(task_id)?;
    if !is_tracked(habit) {
        return None;
    }
    let days = HabitDays::read(habit, project.root_tasks(), timezone, now, today);
    let step = match days.record(day) {
        // The last occurrence of a series that ended still carries the rule:
        // deleting it would delete the habit, so it is opened again instead.
        Some(id) if id == habit.id => Step::Reopen(id),
        Some(id)
            if day == today
                && state
                    .successors
                    .get(&id)
                    .is_some_and(|successor| successor_is_untouched(state, successor)) =>
        {
            Step::Reopen(id)
        }
        Some(id) => Step::Delete(id),
        None if day == today => {
            if habit.status == DomainStatus::Completed {
                return None;
            }
            Step::Complete(habit.id)
        }
        None => Step::Add(Box::new(past_record(
            habit,
            day,
            timezone,
            now,
            next_sibling_index(project, habit),
            state.current_user?,
        )?)),
    };
    Some((days.mark(day), step))
}

/// Stores a past day's occurrence and reloads; the cell goes back when the
/// save fails.
fn spawn_add<R>(
    weak: &Weak<AppWindow>,
    state: &Arc<Mutex<SharedState>>,
    repositories: &Arc<R>,
    runtime: &Handle,
    timezone: DisplayTimezone,
    record: Task,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let weak = weak.clone();
    let state = Arc::clone(state);
    let repositories = Arc::clone(repositories);
    runtime.spawn(async move {
        match add(repositories.as_ref(), &record).await {
            Ok(()) => {
                reload_projects(&weak, &state, &repositories, timezone).await;
            }
            Err(error) => {
                let ui_error = UiError::from(error);
                tracing::error!(%ui_error, "failed to record a habit's day");
                schedule::refresh_later(&weak, &state);
                report_error(&weak, ui_error.code());
            }
        }
    });
}

async fn add<R>(repositories: &R, record: &Task) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let project_id = &record.project_id;
    let user_id = &record.updated_by;
    task_facades::create_task(repositories, project_id, record, user_id).await?;
    for tag_id in &record.tag_ids {
        task_facades::add_task_tag_relation(repositories, project_id, &record.id, tag_id, user_id)
            .await?;
    }
    Ok(())
}

/// Publishes a row for every habit that matches the search, in stored order.
///
/// As many rows as are already shown are rewritten in place, so ticking a day
/// keeps the scroll position. The task behind a row is no guide here: ticking
/// today hands the row on to the next occurrence.
pub(super) fn publish(
    window: &AppWindow,
    state: &SharedState,
    marks: &Marks,
    timezone: DisplayTimezone,
    period: &Period,
    now: DateTime<Utc>,
) {
    let rows = habit_rows(state, marks, timezone, period, now);
    let app_state = window.global::<AppState>();
    let shown = app_state.get_habit_rows();
    if shown.row_count() != rows.len() {
        app_state.set_habit_rows(ModelRc::new(VecModel::from(rows)));
        return;
    }
    for (index, row) in rows.into_iter().enumerate() {
        shown.set_row_data(index, row);
    }
}

fn habit_rows(
    state: &SharedState,
    marks: &Marks,
    timezone: DisplayTimezone,
    period: &Period,
    now: DateTime<Utc>,
) -> Vec<HabitRow> {
    state
        .live_tasks()
        .filter(|(_, _, task)| is_tracked(task) && marks.get(&task.id) == Some(&true))
        .map(|(project, _, task)| habit_row(project, task, timezone, period, now))
        .collect()
}

fn habit_row(
    project: &ProjectTree,
    task: &TaskTree,
    timezone: DisplayTimezone,
    period: &Period,
    now: DateTime<Utc>,
) -> HabitRow {
    let today = schedule::day_of(now, timezone);
    let until = period.dates().last().unwrap_or(today).max(today);
    let days = HabitDays::read(task, project.root_tasks(), timezone, now, until);
    let cells: Vec<HabitCell> = period
        .dates()
        .map(|day| HabitCell {
            mark: to_mark(days.mark(day)),
            future: day > today,
        })
        .collect();
    let (done, planned) = days.tally(period.dates());
    let color = schedule::project_color(project);
    HabitRow {
        task_id: task.id.as_str().into(),
        title: task.title.as_str().into(),
        cells: ModelRc::new(VecModel::from(cells)),
        done_count: schedule::to_index(done),
        planned_count: schedule::to_index(planned),
        streak: schedule::to_index(days.streak(today)),
        color: schedule::brush(color),
        has_color: color.is_some(),
    }
}

/// The rows of `AppState.tasks` in the order the habit view shows them, for
/// the keyboard. `None` when it is not showing.
pub(super) fn walk_order(window: &AppWindow) -> Option<Vec<usize>> {
    let app_state = window.global::<AppState>();
    if app_state.get_task_view() != TaskView::Habit {
        return None;
    }
    let tasks = app_state.get_tasks();
    let order = app_state
        .get_habit_rows()
        .iter()
        .filter_map(|habit| tasks.iter().position(|task| task.id == habit.task_id))
        .collect();
    Some(order)
}

fn to_mark(mark: Mark) -> HabitMark {
    match mark {
        Mark::Off => HabitMark::Off,
        Mark::Planned => HabitMark::Planned,
        Mark::Done => HabitMark::Done,
    }
}

fn date(year: i32, month: i32, day: i32) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(year, u32::try_from(month).ok()?, u32::try_from(day).ok()?)
}

/// The position of `day` among the days shown.
fn column_of(window: &AppWindow, day: NaiveDate) -> Option<usize> {
    window
        .global::<AppState>()
        .get_schedule_days()
        .iter()
        .position(|shown| date(shown.year, shown.month, shown.day) == Some(day))
}

fn row_of(window: &AppWindow, task_id: &str) -> Option<HabitRow> {
    window
        .global::<AppState>()
        .get_habit_rows()
        .iter()
        .find(|row| row.task_id == task_id)
}

fn shown_mark(window: &AppWindow, task_id: &str, day: NaiveDate) -> Option<HabitMark> {
    row_of(window, task_id)?
        .cells
        .row_data(column_of(window, day)?)
        .map(|cell| cell.mark)
}

/// Ticks or clears a day ahead of the save. The counts follow with the reload.
fn show_mark(window: &AppWindow, task_id: &str, day: NaiveDate, done: bool) {
    let Some((row, column)) = row_of(window, task_id).zip(column_of(window, day)) else {
        return;
    };
    let Some(mut cell) = row.cells.row_data(column) else {
        return;
    };
    cell.mark = if done {
        HabitMark::Done
    } else {
        HabitMark::Planned
    };
    row.cells.set_row_data(column, cell);
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
    use flequit_model::types::datetime_calendar_types::RecurrenceUnit;
    use flequit_model::types::id_types::{RecurrenceRuleId, UserId};

    use super::super::Successor;
    use super::super::tests::{list_named, project_named, task_named};
    use super::*;
    use crate::viewmodels::recurrence::next_task;
    use crate::viewmodels::schedule::{Scale, WeekStart};

    const TZ: DisplayTimezone = DisplayTimezone::Utc;

    // December 2026: the 14th is a Monday, and today is Thursday the 17th.
    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
    }

    fn day(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    fn week() -> Period {
        Period::calendar(Scale::Week, day(17), WeekStart::Monday)
    }

    fn daily(max_occurrences: Option<i32>) -> RecurrenceRule {
        RecurrenceRule {
            id: RecurrenceRuleId::new(),
            unit: RecurrenceUnit::Day,
            interval: 1,
            days_of_week: None,
            details: None,
            adjustment: None,
            end_date: None,
            max_occurrences,
            created_at: at(1, 0),
            updated_at: at(1, 0),
            deleted: false,
            updated_by: UserId::new(),
        }
    }

    /// Work › Inbox › Run (daily, due today, done on the 15th and the 16th),
    /// and Pay rent, which repeats without being a habit.
    fn state() -> SharedState {
        let run = TaskTree {
            plan_end_date: Some(at(17, 9)),
            recurrence_rule: Some(daily(None)),
            is_habit: true,
            ..task_named("Run")
        };
        let done = |date: u32| TaskTree {
            status: DomainStatus::Completed,
            plan_end_date: Some(at(date, 9)),
            do_end_date: Some(at(date, 10)),
            series_id: Some(run.id),
            is_habit: true,
            ..task_named("Run")
        };
        let rent = TaskTree {
            plan_end_date: Some(at(17, 9)),
            recurrence_rule: Some(daily(None)),
            ..task_named("Pay rent")
        };
        let tasks = vec![done(15), done(16), run.clone(), rent];
        SharedState {
            trees: vec![project_named("Work", vec![list_named("Inbox", tasks)])],
            current_user: Some(UserId::new()),
            ..SharedState::default()
        }
    }

    fn inbox(state: &mut SharedState) -> &mut Vec<TaskTree> {
        &mut state.trees[0].task_lists[0].tasks
    }

    fn mark_all(state: &SharedState) -> Marks {
        state
            .live_tasks()
            .map(|(_, _, task)| (task.id, true))
            .collect()
    }

    fn toggle(state: &SharedState, task_id: TaskId, date: u32) -> Option<Step> {
        plan_toggle(state, &task_id.as_str(), day(date), TZ, at(17, 15)).map(|(_, step)| step)
    }

    #[test]
    fn a_habit_gets_one_row_however_many_occurrences_it_has() {
        use HabitMark::{Done, Off, Planned};

        let state = state();
        let rows = habit_rows(&state, &mark_all(&state), TZ, &week(), at(17, 15));

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Run");
        let cells: Vec<(HabitMark, bool)> = rows[0]
            .cells
            .iter()
            .map(|cell| (cell.mark, cell.future))
            .collect();
        assert_eq!(
            cells,
            [
                (Off, false),
                (Done, false),
                (Done, false),
                (Planned, false),
                (Planned, true),
                (Planned, true),
                (Planned, true),
            ]
        );
        assert_eq!((rows[0].done_count, rows[0].planned_count), (2, 6));
        assert_eq!(rows[0].streak, 2);
    }

    #[test]
    fn a_habit_the_search_leaves_out_has_no_row() {
        let state = state();
        assert!(habit_rows(&state, &Marks::new(), TZ, &week(), at(17, 15)).is_empty());
    }

    #[test]
    fn pressing_today_completes_the_open_occurrence() {
        let state = state();
        let run = state.trees[0].task_lists[0].tasks[2].id;
        assert!(matches!(toggle(&state, run, 17), Some(Step::Complete(id)) if id == run));
        // The days ahead cannot be pressed, nor can a task that is no habit.
        assert!(toggle(&state, run, 18).is_none());
        let rent = state.trees[0].task_lists[0].tasks[3].id;
        assert!(toggle(&state, rent, 17).is_none());
    }

    #[test]
    fn pressing_a_past_day_adds_or_removes_its_occurrence() {
        let state = state();
        let tasks = &state.trees[0].task_lists[0].tasks;
        let run = tasks[2].id;

        let Some(Step::Add(record)) = toggle(&state, run, 14) else {
            panic!("a past day that was not done takes a record");
        };
        assert_eq!(record.series_id, Some(run));
        assert_eq!(record.do_end_date, Some(at(14, 12)));
        assert!(matches!(toggle(&state, run, 15), Some(Step::Delete(id)) if id == tasks[0].id));
    }

    #[test]
    fn taking_today_back_also_withdraws_an_untouched_successor() {
        let mut state = state();
        let run = inbox(&mut state)[2].clone();
        let created = next_task(&run, at(17, 15), TZ, 9, UserId::new()).unwrap();
        assert_eq!(created.task.series_id, Some(run.id));
        assert!(created.task.is_habit);

        // What the list holds once the completion is stored and reloaded.
        let next = TaskTree {
            id: created.task.id,
            plan_end_date: created.task.plan_end_date,
            series_id: created.task.series_id,
            recurrence_rule: created.task.recurrence_rule.clone(),
            ..run.clone()
        };
        let tasks = inbox(&mut state);
        tasks[2].status = DomainStatus::Completed;
        tasks[2].do_end_date = Some(at(17, 14));
        tasks[2].recurrence_rule = None;
        tasks.push(next.clone());

        // After a restart nothing says the next one is untouched, so only the
        // record goes and the next occurrence carries the habit on.
        assert!(matches!(toggle(&state, next.id, 17), Some(Step::Delete(id)) if id == run.id));

        state.successors.insert(
            run.id,
            Successor {
                created,
                rule_before: daily(None),
            },
        );
        assert!(matches!(toggle(&state, next.id, 17), Some(Step::Reopen(id)) if id == run.id));
    }

    #[test]
    fn the_last_occurrence_of_a_series_is_reopened_rather_than_deleted() {
        let mut state = state();
        let last = &mut inbox(&mut state)[2];
        last.recurrence_rule = Some(daily(Some(1)));
        last.status = DomainStatus::Completed;
        last.do_end_date = Some(at(16, 18));
        let id = last.id;

        assert!(matches!(toggle(&state, id, 16), Some(Step::Reopen(found)) if found == id));
        // Nothing is left to complete today.
        assert!(toggle(&state, id, 17).is_none());
    }
}
