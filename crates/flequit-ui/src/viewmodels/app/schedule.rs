//! The calendar and the Gantt chart: which one is shown and around which
//! date, their models, and moving a task by dragging it.
//!
//! The layout itself is worked out in `viewmodels::schedule`; this module
//! feeds it the tasks the search lists and publishes what comes back
//! (`docs/ja/develop/design/ui/page/main/schedule.md`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Utc};
use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::task_facades;
use flequit_core::services::task_service::finished_at;
use flequit_model::models::task_projects::project::ProjectTree;
use flequit_model::models::task_projects::task::{PartialTask, TaskTree};
use flequit_model::types::id_types::{ProjectId, TaskId, UserId};
use flequit_model::types::task_types::TaskStatus as DomainStatus;
use flequit_platform::runtime::Handle;
use flequit_query::tasks::live_children;
use slint::{Brush, Color, ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use super::query::refresh_tasks;
use super::{
    SharedState, display_settings, habit, indexed_task_row, report_error, retry, show_from_tree,
    sync_selected_task, update_tasks, write_again,
};
use crate::UiError;
use crate::adapters::color::parse_hex;
use crate::adapters::datetime::{DateTimeDisplaySettings, DisplayTimezone};
use crate::bindings::{
    Actions, AppState, AppWindow, CalendarBlock, CalendarChip, GanttRow, GanttRowKind, GanttSpan,
    ScheduleDay, ScheduleEdge, ScheduleScale, SettingsState as UiSettingsState, TaskView,
};
use crate::viewmodels::schedule::period::step as step_anchor;
use crate::viewmodels::schedule::span::{local, utc};
use crate::viewmodels::schedule::{
    CalendarSegment, Edge, Moved, Period, Scale, Span, WeekStart, future_spans, month_cells,
    offset_of, reschedule, task_span, week_segments,
};

/// The session state of the two task views that draw time. Which view is
/// shown is `SharedState.task_view`, shared with the list, grid and kanban.
#[derive(Debug)]
pub(super) struct ScheduleView {
    calendar_scale: ScheduleScale,
    gantt_scale: ScheduleScale,
    /// The date the shown period is built around. `None` follows today.
    anchor: Option<NaiveDate>,
    /// Gantt rows folded by hand, by `GanttRow.key`. Everything starts open.
    collapsed: HashSet<String>,
    /// Used when the settings carry no timezone. Set when the window is bound.
    fallback_timezone: DisplayTimezone,
}

impl Default for ScheduleView {
    fn default() -> Self {
        Self {
            calendar_scale: ScheduleScale::Week,
            gantt_scale: ScheduleScale::Week,
            anchor: None,
            collapsed: HashSet::new(),
            fallback_timezone: DisplayTimezone::System,
        }
    }
}

/// Whether `view` draws a period of time, so its models have to be built at
/// all. The list, grid and kanban draw none.
pub(super) fn draws_time(view: TaskView) -> bool {
    matches!(view, TaskView::Calendar | TaskView::Gantt | TaskView::Habit)
}

impl ScheduleView {
    fn scale(&self, view: TaskView) -> ScheduleScale {
        match view {
            TaskView::Gantt => self.gantt_scale,
            // Habits are kept by the week.
            TaskView::Habit => ScheduleScale::Week,
            _ => self.calendar_scale,
        }
    }

    /// The days `view` covers. `None` for the views that draw no time.
    fn period(&self, view: TaskView, today: NaiveDate, week_start: WeekStart) -> Option<Period> {
        let anchor = self.anchor.unwrap_or(today);
        match view {
            TaskView::List | TaskView::Grid | TaskView::Kanban => None,
            TaskView::Calendar => Some(Period::calendar(
                scale(self.calendar_scale),
                anchor,
                week_start,
            )),
            TaskView::Gantt => Some(Period::gantt(scale(self.gantt_scale), anchor, week_start)),
            TaskView::Habit => Some(Period::calendar(Scale::Week, anchor, week_start)),
        }
    }
}

fn scale(scale: ScheduleScale) -> Scale {
    match scale {
        ScheduleScale::Month => Scale::Month,
        ScheduleScale::Week => Scale::Week,
        ScheduleScale::Day => Scale::Day,
    }
}

fn edge(edge: ScheduleEdge) -> Edge {
    match edge {
        ScheduleEdge::Move => Edge::Move,
        ScheduleEdge::Start => Edge::Start,
        ScheduleEdge::End => Edge::End,
    }
}

/// The tasks the search lists, at any depth, and whether each matches itself
/// (`false`: listed only for what matches below it). Filled while the task
/// list is rebuilt, so all three views agree on what the search finds.
pub(super) type Marks = HashMap<TaskId, bool>;

/// Registers the view switch, the navigation, and dragging.
pub(super) fn bind<R>(
    window: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    repositories: &Arc<R>,
    runtime: &Handle,
    timezone: DisplayTimezone,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    state
        .lock()
        .expect("shared state poisoned")
        .schedule
        .fallback_timezone = timezone;
    let actions = window.global::<Actions>();

    // `Actions.change-task-view` is bound with the other views in `app.rs`,
    // since the choice is saved; it publishes the scales through `publish_view`.
    {
        let weak = window.as_weak();
        let state = Arc::clone(state);
        actions.on_change_schedule_scale(move |new_scale| {
            change_view(&weak, &state, timezone, |state| match state.task_view {
                TaskView::Gantt => state.schedule.gantt_scale = new_scale,
                _ => state.schedule.calendar_scale = new_scale,
            });
        });
    }
    {
        let weak = window.as_weak();
        let state = Arc::clone(state);
        actions.on_step_schedule(move |delta| {
            let Some(window) = weak.upgrade() else { return };
            let today = today(&display_settings(&window, timezone));
            change_view(&weak, &state, timezone, |state| {
                let schedule = &mut state.schedule;
                schedule.anchor = (delta != 0).then(|| {
                    step_anchor(
                        scale(schedule.scale(state.task_view)),
                        schedule.anchor.unwrap_or(today),
                        delta,
                    )
                });
            });
        });
    }
    {
        let weak = window.as_weak();
        let state = Arc::clone(state);
        actions.on_open_calendar_day(move |year, month, day| {
            let Some(date) = u32::try_from(month)
                .ok()
                .zip(u32::try_from(day).ok())
                .and_then(|(month, day)| NaiveDate::from_ymd_opt(year, month, day))
            else {
                return;
            };
            change_view(&weak, &state, timezone, |state| {
                state.switch_task_view(TaskView::Calendar);
                state.schedule.calendar_scale = ScheduleScale::Day;
                state.schedule.anchor = Some(date);
            });
        });
    }
    {
        let weak = window.as_weak();
        let state = Arc::clone(state);
        actions.on_toggle_gantt_row(move |key| {
            let key = key.to_string();
            change_view(&weak, &state, timezone, |state| {
                let collapsed = &mut state.schedule.collapsed;
                if !collapsed.remove(&key) {
                    collapsed.insert(key);
                }
            });
        });
    }

    let weak = window.as_weak();
    let state = Arc::clone(state);
    let repositories = Arc::clone(repositories);
    let runtime = runtime.clone();
    actions.on_reschedule_task(move |task_id, dragged, offset| {
        let Some(window) = weak.upgrade() else { return };
        let display = display_settings(&window, timezone);
        let settings = window.global::<UiSettingsState>();
        let step = i64::from(settings.get_schedule_snap_minutes());
        let week_start = WeekStart::from_setting(settings.get_week_start().as_str());

        let planned = {
            let mut guard = state.lock().expect("shared state poisoned");
            plan_reschedule(
                &mut guard,
                task_id.as_str(),
                edge(dragged),
                i64::from(offset),
                step,
                week_start,
                &display,
            )
        };
        let Some(planned) = planned else { return };
        let Some((project_id, user_id)) = planned.owner else {
            tracing::error!(%task_id, "cannot move a task: unknown project or user");
            unpatch_cached(
                &mut state.lock().expect("shared state poisoned"),
                planned.before,
            );
            report_error(&weak, "task.save-failed");
            return;
        };
        follow(&window, &state, &task_id, timezone);

        let ticket = retry::begin(&weak, &state);
        let weak = weak.clone();
        let state = Arc::clone(&state);
        let repositories = Arc::clone(&repositories);
        runtime.spawn(async move {
            let result = task_facades::update_task(
                repositories.as_ref(),
                &project_id,
                &planned.id,
                &planned.patch,
                &user_id,
            )
            .await;
            if let Err(error) = result {
                let ui_error = UiError::from(error);
                tracing::error!(%ui_error, %task_id, "failed to move a task");
                restore(&weak, &state, planned.before, timezone);
                let code = ui_error.code();
                retry::report_failed_write(
                    &weak,
                    &state,
                    ticket,
                    &ui_error,
                    code,
                    move |context| {
                        write_again(context, &repositories, None, {
                            let repositories = Arc::clone(&repositories);
                            move || {
                                update_tasks(
                                    repositories,
                                    project_id,
                                    vec![(planned.id, planned.patch)],
                                    user_id,
                                )
                            }
                        });
                    },
                );
            }
        });
    });
}

/// Changes what is drawn (never the tasks) and redraws it.
fn change_view(
    weak: &Weak<AppWindow>,
    state: &Arc<Mutex<SharedState>>,
    timezone: DisplayTimezone,
    change: impl FnOnce(&mut SharedState),
) {
    change(&mut state.lock().expect("shared state poisoned"));
    if let Some(window) = weak.upgrade() {
        publish_view(&window, state);
        refresh_tasks(&window, state, timezone);
    }
}

/// A move already shown in the cached tree, waiting to be saved.
struct Planned {
    id: TaskId,
    owner: Option<(ProjectId, UserId)>,
    patch: PartialTask,
    before: CachedFields,
}

/// Works out where a drop leaves the task and applies it to the cached tree.
/// `None` when the drop changes nothing or names no task the view shows.
fn plan_reschedule(
    state: &mut SharedState,
    task_id: &str,
    edge: Edge,
    offset: i64,
    step: i64,
    week_start: WeekStart,
    display: &DateTimeDisplaySettings,
) -> Option<Planned> {
    let timezone = display.timezone;
    let period = state
        .schedule
        .period(state.task_view, today(display), week_start)?;
    let id = TaskId::try_from_str(task_id).ok()?;
    let owner = state.project_of_task(task_id).zip(state.current_user);
    let (_, task) = state.task_with_project(task_id)?;
    let span = task_span(task, timezone)?;
    let is_range = task.is_range_date == Some(true);
    let moved = reschedule(&span, is_range, period.start(), edge, offset, step)?;
    let patch = match moved {
        Moved::Due(due) => PartialTask {
            plan_end_date: Some(Some(utc(due, timezone)?)),
            ..Default::default()
        },
        Moved::Range { start, end } => PartialTask {
            plan_start_date: Some(Some(utc(start, timezone)?)),
            plan_end_date: Some(Some(utc(end, timezone)?)),
            is_range_date: Some(Some(true)),
            ..Default::default()
        },
    };
    let before = patch_cached(state, task_id, &patch)?;
    Some(Planned {
        id,
        owner,
        patch,
        before,
    })
}

/// The fields of a cached task that the views draw and an edit can change,
/// captured before the edit so a failed save can put them back.
#[derive(Debug, Clone)]
pub(super) struct CachedFields {
    id: TaskId,
    title: String,
    status: DomainStatus,
    plan_start_date: Option<DateTime<Utc>>,
    plan_end_date: Option<DateTime<Utc>>,
    is_range_date: Option<bool>,
    do_end_date: Option<DateTime<Utc>>,
    is_habit: bool,
}

impl CachedFields {
    fn capture(task: &TaskTree) -> Self {
        Self {
            id: task.id,
            title: task.title.clone(),
            status: task.status.clone(),
            plan_start_date: task.plan_start_date,
            plan_end_date: task.plan_end_date,
            is_range_date: task.is_range_date,
            do_end_date: task.do_end_date,
            is_habit: task.is_habit,
        }
    }

    fn restore(self, task: &mut TaskTree) {
        task.title = self.title;
        task.status = self.status;
        task.plan_start_date = self.plan_start_date;
        task.plan_end_date = self.plan_end_date;
        task.is_range_date = self.is_range_date;
        task.do_end_date = self.do_end_date;
        task.is_habit = self.is_habit;
    }
}

/// Applies the drawn fields of `patch` to the cached task, so the calendar
/// and the Gantt chart follow an edit without waiting for a reload. Returns
/// what they were, or `None` when the task is not cached.
pub(super) fn patch_cached(
    state: &mut SharedState,
    task_id: &str,
    patch: &PartialTask,
) -> Option<CachedFields> {
    let id = TaskId::try_from_str(task_id).ok()?;
    let task = state
        .trees
        .iter_mut()
        .find_map(|tree| tree.find_task_mut(&id))?;
    let before = CachedFields::capture(task);
    if let Some(title) = &patch.title {
        task.title.clone_from(title);
    }
    if let Some(status) = &patch.status {
        // Storage records the moment itself; this one only stands in for it
        // until the next reload.
        if let Some(finished) = finished_at(&task.status, status, Utc::now()) {
            task.do_end_date = finished;
        }
        task.status = status.clone();
    }
    if let Some(is_habit) = patch.is_habit {
        task.is_habit = is_habit;
    }
    if let Some(start) = patch.plan_start_date {
        task.plan_start_date = start;
    }
    if let Some(end) = patch.plan_end_date {
        task.plan_end_date = end;
    }
    if let Some(range) = patch.is_range_date {
        task.is_range_date = range;
    }
    Some(before)
}

/// Puts a cached task back as it was before an edit that failed to save.
pub(super) fn unpatch_cached(state: &mut SharedState, before: CachedFields) {
    if let Some(task) = state
        .trees
        .iter_mut()
        .find_map(|tree| tree.find_task_mut(&before.id))
    {
        before.restore(task);
    }
}

/// Undoes a move whose save failed, on the UI thread.
fn restore(
    weak: &Weak<AppWindow>,
    state: &Arc<Mutex<SharedState>>,
    before: CachedFields,
    timezone: DisplayTimezone,
) {
    let state = Arc::clone(state);
    let task_id = SharedString::from(before.id.as_str());
    let posted = weak.upgrade_in_event_loop(move |window| {
        unpatch_cached(&mut state.lock().expect("shared state poisoned"), before);
        follow(&window, &state, &task_id, timezone);
    });
    if let Err(error) = posted {
        tracing::error!(%error, "could not put a moved task back");
    }
}

/// Redraws every view after a cached task changed, keeping the detail pane
/// on it when it is the one shown there.
fn follow(
    window: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    task_id: &SharedString,
    timezone: DisplayTimezone,
) {
    refresh_tasks(window, state, timezone);
    let app_state = window.global::<AppState>();
    if app_state.get_selected_task_id() != *task_id {
        return;
    }
    if indexed_task_row(window, task_id).is_some() {
        sync_selected_task(window, task_id);
    } else {
        show_from_tree(window, state, task_id, timezone);
    }
}

/// Redraws the calendar, the Gantt chart or the habits alone, after an edit that leaves
/// the task list's rows as they are. Safe to call from any thread.
pub(super) fn refresh_later(weak: &Weak<AppWindow>, state: &Arc<Mutex<SharedState>>) {
    let state = Arc::clone(state);
    let posted = weak.upgrade_in_event_loop(move |window| {
        let timezone = {
            let guard = state.lock().expect("shared state poisoned");
            if !draws_time(guard.task_view) {
                return;
            }
            guard.schedule.fallback_timezone
        };
        super::query::refresh_schedule(&window, &state, timezone);
    });
    if let Err(error) = posted {
        tracing::error!(%error, "could not redraw the calendar");
    }
}

/// Publishes the view switch and the scales.
pub(super) fn publish_view(window: &AppWindow, state: &Arc<Mutex<SharedState>>) {
    let guard = state.lock().expect("shared state poisoned");
    let app_state = window.global::<AppState>();
    app_state.set_task_view(guard.task_view);
    app_state.set_calendar_scale(guard.schedule.calendar_scale);
    app_state.set_gantt_scale(guard.schedule.gantt_scale);
}

fn today(display: &DateTimeDisplaySettings) -> NaiveDate {
    day_of(Utc::now(), display.timezone)
}

/// The day `at` falls on in the display timezone.
pub(super) fn day_of(at: DateTime<Utc>, timezone: DisplayTimezone) -> NaiveDate {
    local(&at, timezone).map_or_else(|| at.date_naive(), |at| at.date())
}

/// Rebuilds the models of the calendar, the Gantt chart or the habits,
/// whichever is shown, from the tasks `marks` lists.
pub(super) fn publish(
    window: &AppWindow,
    state: &SharedState,
    marks: &Marks,
    display: &DateTimeDisplaySettings,
) {
    let settings = window.global::<UiSettingsState>();
    let week_start = WeekStart::from_setting(settings.get_week_start().as_str());
    let timezone = display.timezone;
    let now = local(&Utc::now(), timezone).unwrap_or_else(|| Utc::now().naive_utc());
    let view = state.task_view;
    let Some(period) = state.schedule.period(view, now.date(), week_start) else {
        return;
    };
    let scale = scale(state.schedule.scale(view));
    let app_state = window.global::<AppState>();

    let now_offset = offset_of(period.start(), now);
    app_state.set_schedule_now(if (0..period.minutes()).contains(&now_offset) {
        to_minutes(now_offset)
    } else {
        -1
    });
    let anchor = state.schedule.anchor.unwrap_or(now.date());
    app_state.set_schedule_title(SharedString::from(title(scale, anchor, &period)));

    match view {
        TaskView::List | TaskView::Grid | TaskView::Kanban => {}
        TaskView::Calendar => {
            let entries = calendar_entries(state, marks, timezone, &period);
            publish_calendar(window, &entries, scale, &period, now.date(), anchor);
        }
        TaskView::Gantt => {
            let rows = gantt_rows(state, marks, timezone, &period);
            app_state.set_gantt_rows(ModelRc::new(VecModel::from(rows)));
            app_state.set_schedule_days(days(&period, now.date(), None, &[]));
        }
        TaskView::Habit => {
            app_state.set_schedule_days(days(&period, now.date(), None, &[]));
            habit::publish(window, state, marks, timezone, &period, Utc::now());
        }
    }
}

/// One thing the calendar draws: a task, or a future occurrence of one.
struct Entry<'a> {
    task: &'a TaskTree,
    /// The task a subtask sits under, named beside it since the calendar
    /// draws it away from its parent. `None` for a top-level task.
    parent: Option<&'a TaskTree>,
    color: Option<Color>,
    span: Span,
    occurrence: bool,
}

/// The tasks matching the search that have dates, with their future
/// occurrences inside `period`.
fn calendar_entries<'a>(
    state: &'a SharedState,
    marks: &Marks,
    timezone: DisplayTimezone,
    period: &Period,
) -> Vec<Entry<'a>> {
    let mut entries = Vec::new();
    for (project, _, root) in state.live_tasks() {
        let color = project_color(project);
        visit_with_parent(root, None, &mut |task, parent| {
            if marks.get(&task.id) != Some(&true) {
                return;
            }
            if let Some(span) = task_span(task, timezone) {
                entries.push(Entry {
                    task,
                    parent,
                    color,
                    span,
                    occurrence: false,
                });
            }
            for span in future_spans(task, timezone, period.start(), period.end()) {
                entries.push(Entry {
                    task,
                    parent,
                    color,
                    span,
                    occurrence: true,
                });
            }
        });
    }
    entries
}

#[cfg(test)]
fn visit<'a>(task: &'a TaskTree, f: &mut impl FnMut(&'a TaskTree)) {
    visit_with_parent(task, None, &mut |task, _| f(task));
}

/// Calls `f` with every live task from `task` down, and the task above each.
fn visit_with_parent<'a>(
    task: &'a TaskTree,
    parent: Option<&'a TaskTree>,
    f: &mut impl FnMut(&'a TaskTree, Option<&'a TaskTree>),
) {
    f(task, parent);
    for child in live_children(task) {
        visit_with_parent(child, Some(task), f);
    }
}

fn parent_title(entry: &Entry<'_>) -> SharedString {
    entry
        .parent
        .map(|parent| SharedString::from(parent.title.as_str()))
        .unwrap_or_default()
}

fn publish_calendar(
    window: &AppWindow,
    entries: &[Entry<'_>],
    scale: Scale,
    period: &Period,
    today: NaiveDate,
    anchor: NaiveDate,
) {
    let app_state = window.global::<AppState>();
    let spans: Vec<Span> = entries.iter().map(|entry| entry.span).collect();
    if scale == Scale::Month {
        let cells = month_cells(&spans, period);
        let mut chips = Vec::new();
        for (cell, (items, date)) in cells.iter().zip(period.dates()).enumerate() {
            for (slot, &item) in items.iter().enumerate() {
                let entry = &entries[item];
                let starts_here = entry.span.start.date() == date;
                chips.push(CalendarChip {
                    task_id: entry.task.id.as_str().into(),
                    title: entry.task.title.as_str().into(),
                    parent_title: parent_title(entry),
                    cell: to_index(cell),
                    slot: to_index(slot),
                    time_label: if starts_here {
                        entry.span.start.format("%H:%M").to_string().into()
                    } else {
                        SharedString::default()
                    },
                    completed: entry.task.status == DomainStatus::Completed,
                    occurrence: entry.occurrence,
                    color: brush(entry.color),
                    has_color: entry.color.is_some(),
                });
            }
        }
        app_state.set_calendar_chips(ModelRc::new(VecModel::from(chips)));
        app_state.set_calendar_blocks(ModelRc::default());
        app_state.set_schedule_days(days(period, today, Some(anchor.month()), &cells));
        return;
    }

    let mut blocks: Vec<CalendarBlock> = week_segments(&spans, period)
        .iter()
        .map(|segment| block(segment, &entries[segment.item], period))
        .collect();
    // Day by day, earliest first: the order a narrow window lists them in.
    // The time grid places each block by itself, so it does not mind.
    blocks.sort_by_key(|block| (block.column, block.start_minute, block.end_minute));
    let mut per_day = vec![Vec::new(); period.dates().count()];
    for (index, block) in blocks.iter().enumerate() {
        if let Some(day) = usize::try_from(block.column)
            .ok()
            .and_then(|column| per_day.get_mut(column))
        {
            day.push(index);
        }
    }
    app_state.set_calendar_blocks(ModelRc::new(VecModel::from(blocks)));
    app_state.set_calendar_chips(ModelRc::default());
    app_state.set_schedule_days(days(period, today, None, &per_day));
}

fn block(segment: &CalendarSegment, entry: &Entry<'_>, period: &Period) -> CalendarBlock {
    CalendarBlock {
        task_id: entry.task.id.as_str().into(),
        title: entry.task.title.as_str().into(),
        parent_title: parent_title(entry),
        column: i32::try_from(segment.column).unwrap_or(i32::MAX),
        start_minute: to_minutes(segment.start_minute),
        end_minute: to_minutes(segment.end_minute),
        task_start: to_minutes(offset_of(period.start(), entry.span.start)),
        task_end: to_minutes(offset_of(period.start(), entry.span.end)),
        first: segment.first,
        last: segment.last,
        lane: i32::try_from(segment.lane).unwrap_or(0),
        lanes: i32::try_from(segment.lanes).unwrap_or(1),
        time_label: time_label(&entry.span).into(),
        completed: entry.task.status == DomainStatus::Completed,
        occurrence: entry.occurrence,
        color: brush(entry.color),
        has_color: entry.color.is_some(),
    }
}

fn days(
    period: &Period,
    today: NaiveDate,
    month: Option<u32>,
    cells: &[Vec<usize>],
) -> ModelRc<ScheduleDay> {
    let days: Vec<ScheduleDay> = period
        .dates()
        .enumerate()
        .map(|(index, date)| ScheduleDay {
            year: date.year(),
            month: i32::try_from(date.month()).unwrap_or(1),
            day: i32::try_from(date.day()).unwrap_or(1),
            weekday: i32::try_from(date.weekday().num_days_from_sunday()).unwrap_or(0),
            today: date == today,
            in_month: month.is_none_or(|month| date.month() == month),
            count: cells.get(index).map_or(0, |items| to_index(items.len())),
        })
        .collect();
    ModelRc::new(VecModel::from(days))
}

/// One row per project, list and task the search lists, in stored order,
/// with what the folded rows hide left out.
fn gantt_rows(
    state: &SharedState,
    marks: &Marks,
    timezone: DisplayTimezone,
    period: &Period,
) -> Vec<GanttRow> {
    let context = GanttContext {
        marks,
        timezone,
        period,
        collapsed: &state.schedule.collapsed,
    };
    let mut rows = Vec::new();
    for project in state.live_projects() {
        let color = project_color(project);
        let mut below = Vec::new();
        let mut bounds = Bounds::default();
        for list in project
            .task_lists
            .iter()
            .filter(|list| !list.deleted && !list.is_archived)
        {
            let mut tasks = Vec::new();
            let mut list_bounds = Bounds::default();
            for task in roots(&list.tasks) {
                context.push_task(task, 2, color, &mut tasks, &mut list_bounds);
            }
            if tasks.is_empty() {
                continue;
            }
            let key = format!("list:{}", list.id.as_str());
            let collapsed = context.collapsed.contains(&key);
            below.push(context.summary(
                GanttRowKind::TaskList,
                list.id.as_str(),
                key,
                &list.name,
                1,
                collapsed,
                &list_bounds,
                color,
            ));
            if !collapsed {
                below.extend(tasks);
            }
            bounds.include(&list_bounds);
        }
        for task in roots(&project.tasks) {
            context.push_task(task, 1, color, &mut below, &mut bounds);
        }
        if below.is_empty() {
            continue;
        }
        let key = format!("project:{}", project.id.as_str());
        let collapsed = context.collapsed.contains(&key);
        rows.push(context.summary(
            GanttRowKind::Project,
            project.id.as_str(),
            key,
            &project.name,
            0,
            collapsed,
            &bounds,
            color,
        ));
        if !collapsed {
            rows.extend(below);
        }
    }
    rows
}

fn roots(tasks: &[TaskTree]) -> impl Iterator<Item = &TaskTree> {
    tasks
        .iter()
        .filter(|task| !task.deleted && !task.is_archived)
}

/// The earliest and latest moment of the tasks under a row.
#[derive(Debug, Default)]
struct Bounds {
    span: Option<Span>,
}

impl Bounds {
    fn add(&mut self, span: &Span) {
        self.span = Some(match self.span {
            Some(current) => Span {
                start: current.start.min(span.start),
                end: current.end.max(span.end),
            },
            None => *span,
        });
    }

    fn include(&mut self, other: &Bounds) {
        if let Some(span) = &other.span {
            self.add(span);
        }
    }
}

struct GanttContext<'a> {
    marks: &'a Marks,
    timezone: DisplayTimezone,
    period: &'a Period,
    collapsed: &'a HashSet<String>,
}

impl GanttContext<'_> {
    fn offset(&self, at: NaiveDateTime) -> i32 {
        to_minutes(offset_of(self.period.start(), at))
    }

    /// Appends the task's row and, unless it is folded, its subtasks' rows.
    /// `bounds` takes in everything below, folded or not.
    fn push_task(
        &self,
        task: &TaskTree,
        depth: i32,
        color: Option<Color>,
        rows: &mut Vec<GanttRow>,
        bounds: &mut Bounds,
    ) {
        let Some(&matched) = self.marks.get(&task.id) else {
            return;
        };
        let span = task_span(task, self.timezone);
        if let Some(span) = &span {
            bounds.add(span);
        }
        let occurrences: Vec<GanttSpan> =
            future_spans(task, self.timezone, self.period.start(), self.period.end())
                .iter()
                .map(|span| GanttSpan {
                    start: self.offset(span.start),
                    end: self.offset(span.end),
                })
                .collect();

        let mut children = Vec::new();
        for child in live_children(task) {
            self.push_task(child, depth + 1, color, &mut children, bounds);
        }
        let key = format!("task:{}", task.id.as_str());
        let collapsed = !children.is_empty() && self.collapsed.contains(&key);
        rows.push(GanttRow {
            kind: GanttRowKind::Task,
            id: task.id.as_str().into(),
            key: key.into(),
            title: task.title.as_str().into(),
            depth,
            collapsible: !children.is_empty(),
            collapsed,
            dimmed: !matched,
            has_bar: span.is_some(),
            start: span.map_or(0, |span| self.offset(span.start)),
            end: span.map_or(0, |span| self.offset(span.end)),
            completed: task.status == DomainStatus::Completed,
            occurrences: ModelRc::new(VecModel::from(occurrences)),
            color: brush(color),
            has_color: color.is_some(),
        });
        if !collapsed {
            rows.extend(children);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn summary(
        &self,
        kind: GanttRowKind,
        id: String,
        key: String,
        title: &str,
        depth: i32,
        collapsed: bool,
        bounds: &Bounds,
        color: Option<Color>,
    ) -> GanttRow {
        GanttRow {
            kind,
            id: id.into(),
            key: key.into(),
            title: title.into(),
            depth,
            collapsible: true,
            collapsed,
            dimmed: false,
            has_bar: bounds.span.is_some(),
            start: bounds.span.map_or(0, |span| self.offset(span.start)),
            end: bounds.span.map_or(0, |span| self.offset(span.end)),
            completed: false,
            occurrences: ModelRc::default(),
            color: brush(color),
            has_color: color.is_some(),
        }
    }
}

pub(super) fn project_color(project: &ProjectTree) -> Option<Color> {
    project.color.as_deref().and_then(parse_hex)
}

pub(super) fn brush(color: Option<Color>) -> Brush {
    color.map(Brush::from).unwrap_or_default()
}

/// The period's heading, in numbers so it reads the same in every language.
fn title(scale: Scale, anchor: NaiveDate, period: &Period) -> String {
    match scale {
        Scale::Month => anchor.format("%Y-%m").to_string(),
        Scale::Day => period.origin.format("%Y-%m-%d").to_string(),
        Scale::Week => {
            let first = period.origin;
            let last = period.dates().last().unwrap_or(first);
            let end = if last.year() == first.year() {
                last.format("%m-%d")
            } else {
                last.format("%Y-%m-%d")
            };
            format!("{} – {}", first.format("%Y-%m-%d"), end)
        }
    }
}

/// A block's times: `09:00–10:30`, with dates when it spans days.
fn time_label(span: &Span) -> String {
    if span.is_point() {
        span.start.format("%H:%M").to_string()
    } else if span.start.date() == span.end.date() {
        format!(
            "{}–{}",
            span.start.format("%H:%M"),
            span.end.format("%H:%M")
        )
    } else {
        format!(
            "{} – {}",
            span.start.format("%m-%d %H:%M"),
            span.end.format("%m-%d %H:%M")
        )
    }
}

/// Minutes as the view takes them. Far beyond any period shown, so clamping
/// only keeps a wild date from overflowing.
fn to_minutes(minutes: i64) -> i32 {
    i32::try_from(minutes.clamp(-(1 << 30), 1 << 30)).unwrap_or(0)
}

pub(super) fn to_index(index: usize) -> i32 {
    i32::try_from(index).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
    use flequit_model::types::datetime_calendar_types::RecurrenceUnit;
    use flequit_model::types::id_types::RecurrenceRuleId;

    use super::super::tests::{list_named, project_named, task_named};
    use super::*;

    fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 10, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    fn utc_at(day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, day, hour, minute, 0)
            .unwrap()
    }

    fn dated(title: &str, start: Option<DateTime<Utc>>, due: Option<DateTime<Utc>>) -> TaskTree {
        TaskTree {
            plan_start_date: start,
            plan_end_date: due,
            is_range_date: Some(start.is_some()),
            ..task_named(title)
        }
    }

    fn daily() -> RecurrenceRule {
        let now = utc_at(1, 0, 0);
        RecurrenceRule {
            id: RecurrenceRuleId::new(),
            unit: RecurrenceUnit::Day,
            interval: 1,
            days_of_week: None,
            details: None,
            adjustment: None,
            end_date: None,
            max_occurrences: None,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: UserId::new(),
        }
    }

    /// Work › Inbox › Write (5 Oct 9:00–10:00) › Draft (due 6 Oct 10:00),
    /// and Call directly under Work, without dates.
    fn state() -> SharedState {
        let mut write = dated("Write", Some(utc_at(5, 9, 0)), Some(utc_at(5, 10, 0)));
        write.sub_tasks = vec![dated("Draft", None, Some(utc_at(6, 10, 0)))];
        let mut work = project_named("Work", vec![list_named("Inbox", vec![write])]);
        work.tasks = vec![task_named("Call")];
        let empty = project_named("Empty", vec![list_named("Nothing", Vec::new())]);
        let mut state = SharedState {
            trees: vec![work, empty],
            ..SharedState::default()
        };
        state.schedule.anchor = NaiveDate::from_ymd_opt(2026, 10, 5);
        state
    }

    fn mark_all(state: &SharedState) -> Marks {
        let mut marks = Marks::new();
        for (_, _, root) in state.live_tasks() {
            visit(root, &mut |task| {
                marks.insert(task.id, true);
            });
        }
        marks
    }

    fn id_of(state: &SharedState, title: &str) -> TaskId {
        state
            .trees
            .iter()
            .flat_map(ProjectTree::all_tasks)
            .find(|task| task.title == title)
            .map(|task| task.id)
            .unwrap()
    }

    // Monday 5 – Sunday 11 October.
    fn week() -> Period {
        Period::gantt(
            Scale::Week,
            NaiveDate::from_ymd_opt(2026, 10, 5).unwrap(),
            WeekStart::Monday,
        )
    }

    fn outline(rows: &[GanttRow]) -> Vec<(String, i32, bool)> {
        rows.iter()
            .map(|row| (row.title.to_string(), row.depth, row.collapsed))
            .collect()
    }

    #[test]
    fn the_gantt_chart_nests_projects_lists_and_tasks() {
        let state = state();
        let marks = mark_all(&state);
        let rows = gantt_rows(&state, &marks, DisplayTimezone::Utc, &week());
        assert_eq!(
            outline(&rows),
            vec![
                ("Work".to_string(), 0, false),
                ("Inbox".to_string(), 1, false),
                ("Write".to_string(), 2, false),
                ("Draft".to_string(), 3, false),
                ("Call".to_string(), 1, false),
            ]
        );
        // The project's summary runs from the earliest start to the latest due.
        assert!(rows[0].has_bar);
        assert_eq!((rows[0].start, rows[0].end), (9 * 60, 1440 + 10 * 60));
        assert_eq!(rows[0].kind, GanttRowKind::Project);
        // A due date alone is a point; a task without dates has no bar.
        assert_eq!((rows[3].start, rows[3].end), (1440 + 600, 1440 + 600));
        assert!(rows[2].collapsible && !rows[3].collapsible);
        assert!(!rows[4].has_bar);
    }

    #[test]
    fn folded_gantt_rows_hide_what_is_below_them() {
        let mut state = state();
        let marks = mark_all(&state);
        let write = id_of(&state, "Write");
        state
            .schedule
            .collapsed
            .insert(format!("task:{}", write.as_str()));
        let rows = gantt_rows(&state, &marks, DisplayTimezone::Utc, &week());
        assert_eq!(
            outline(&rows),
            vec![
                ("Work".to_string(), 0, false),
                ("Inbox".to_string(), 1, false),
                ("Write".to_string(), 2, true),
                ("Call".to_string(), 1, false),
            ]
        );

        let inbox = state.trees[0].task_lists[0].id;
        state
            .schedule
            .collapsed
            .insert(format!("list:{}", inbox.as_str()));
        let rows = gantt_rows(&state, &marks, DisplayTimezone::Utc, &week());
        assert_eq!(
            outline(&rows),
            vec![
                ("Work".to_string(), 0, false),
                ("Inbox".to_string(), 1, true),
                ("Call".to_string(), 1, false),
            ]
        );
        // Folding keeps the summary of everything below.
        assert_eq!((rows[0].start, rows[0].end), (9 * 60, 1440 + 10 * 60));
    }

    #[test]
    fn the_gantt_chart_shows_only_what_the_search_lists() {
        let state = state();
        let mut marks = Marks::new();
        // Only Draft matches; Write is listed to lead the way down to it.
        marks.insert(id_of(&state, "Write"), false);
        marks.insert(id_of(&state, "Draft"), true);
        let rows = gantt_rows(&state, &marks, DisplayTimezone::Utc, &week());
        assert_eq!(
            rows.iter()
                .map(|row| (row.title.to_string(), row.dimmed))
                .collect::<Vec<_>>(),
            vec![
                ("Work".to_string(), false),
                ("Inbox".to_string(), false),
                ("Write".to_string(), true),
                ("Draft".to_string(), false),
            ]
        );
    }

    #[test]
    fn the_calendar_draws_matching_tasks_and_their_future_occurrences() {
        let mut state = state();
        let write = id_of(&state, "Write");
        if let Some(task) = state.trees[0].find_task_mut(&write) {
            task.recurrence_rule = Some(daily());
        }
        let mut marks = Marks::new();
        marks.insert(write, true);
        marks.insert(id_of(&state, "Draft"), false);
        let entries = calendar_entries(&state, &marks, DisplayTimezone::Utc, &week());
        let drawn: Vec<_> = entries
            .iter()
            .map(|entry| {
                (
                    entry.task.title.as_str(),
                    entry.span.start,
                    entry.occurrence,
                )
            })
            .collect();
        assert_eq!(drawn[0], ("Write", at(5, 9, 0), false));
        // Every following day of the week, an hour long like the task.
        assert_eq!(drawn.len(), 7);
        assert!(
            drawn[1..]
                .iter()
                .all(|(title, _, occurrence)| *title == "Write" && *occurrence)
        );
        assert_eq!(drawn[6].1, at(11, 9, 0));
        assert_eq!(entries[6].span.end, at(11, 10, 0));
    }

    #[test]
    fn a_subtask_on_the_calendar_names_its_parent() {
        let state = state();
        let marks = mark_all(&state);
        let entries = calendar_entries(&state, &marks, DisplayTimezone::Utc, &week());
        let named: Vec<_> = entries
            .iter()
            .map(|entry| (entry.task.title.as_str(), parent_title(entry).to_string()))
            .collect();
        assert_eq!(
            named,
            [("Write", String::new()), ("Draft", "Write".to_string())]
        );
    }

    #[test]
    fn a_drop_moves_the_cached_task_until_the_save_fails() {
        let mut state = state();
        state.task_view = TaskView::Calendar;
        let write = id_of(&state, "Write");
        let display = DateTimeDisplaySettings::new("UTC", "");

        // Dragged to Tuesday 10:07; the step rounds it to 10:00.
        let planned = plan_reschedule(
            &mut state,
            write.as_str().as_str(),
            Edge::Move,
            1440 + 10 * 60 + 7,
            15,
            WeekStart::Monday,
            &display,
        )
        .expect("the drop moves the task");
        assert_eq!(planned.patch.plan_start_date, Some(Some(utc_at(6, 10, 0))));
        assert_eq!(planned.patch.plan_end_date, Some(Some(utc_at(6, 11, 0))));
        let (_, cached) = state.task_with_project(write.as_str().as_str()).unwrap();
        assert_eq!(cached.plan_start_date, Some(utc_at(6, 10, 0)));

        unpatch_cached(&mut state, planned.before);
        let (_, cached) = state.task_with_project(write.as_str().as_str()).unwrap();
        assert_eq!(cached.plan_start_date, Some(utc_at(5, 9, 0)));
        assert_eq!(cached.plan_end_date, Some(utc_at(5, 10, 0)));
    }

    #[test]
    fn pulling_a_due_date_apart_makes_a_range_task() {
        let mut state = state();
        state.task_view = TaskView::Gantt;
        let draft = id_of(&state, "Draft");
        let display = DateTimeDisplaySettings::new("UTC", "");

        let planned = plan_reschedule(
            &mut state,
            draft.as_str().as_str(),
            Edge::Start,
            1440 + 8 * 60,
            30,
            WeekStart::Monday,
            &display,
        )
        .expect("the drop gives the task a start");
        assert_eq!(planned.patch.is_range_date, Some(Some(true)));
        assert_eq!(planned.patch.plan_start_date, Some(Some(utc_at(6, 8, 0))));

        // The list draws neither, so nothing there can be dropped.
        state.task_view = TaskView::List;
        assert!(
            plan_reschedule(
                &mut state,
                draft.as_str().as_str(),
                Edge::Move,
                0,
                30,
                WeekStart::Monday,
                &display,
            )
            .is_none()
        );
    }

    #[test]
    fn headings_read_as_numbers() {
        let anchor = NaiveDate::from_ymd_opt(2026, 10, 24).unwrap();
        let week = Period::calendar(Scale::Week, anchor, WeekStart::Monday);
        assert_eq!(title(Scale::Week, anchor, &week), "2026-10-19 – 10-25");
        let new_year = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let week = Period::calendar(Scale::Week, new_year, WeekStart::Monday);
        assert_eq!(
            title(Scale::Week, new_year, &week),
            "2026-12-28 – 2027-01-03"
        );
        let month = Period::calendar(Scale::Month, anchor, WeekStart::Monday);
        assert_eq!(title(Scale::Month, anchor, &month), "2026-10");
        let day = Period::calendar(Scale::Day, anchor, WeekStart::Monday);
        assert_eq!(title(Scale::Day, anchor, &day), "2026-10-24");
    }

    #[test]
    fn a_block_shows_its_times_and_dates_when_it_spans_days() {
        assert_eq!(time_label(&Span::point(at(5, 9, 0))), "09:00");
        assert_eq!(
            time_label(&Span {
                start: at(5, 9, 0),
                end: at(5, 10, 30)
            }),
            "09:00–10:30"
        );
        assert_eq!(
            time_label(&Span {
                start: at(5, 22, 0),
                end: at(6, 1, 0)
            }),
            "10-05 22:00 – 10-06 01:00"
        );
    }
}
