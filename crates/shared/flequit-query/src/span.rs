//! Where a task and its coming occurrences sit in time.

use std::ops::ControlFlow;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeDelta, Utc};
use flequit_model::models::task_projects::task::TaskTree;
use flequit_model::types::task_types::TaskStatus;

use crate::datetime::{DateTimeParts, DisplayTimezone, from_display_parts, to_display_parts};
use crate::occurrence::walk_occurrences;

/// A task's place in time on the local wall clock. A task with only one date
/// is a point: `start == end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
}

impl Span {
    pub fn point(at: NaiveDateTime) -> Self {
        Self { start: at, end: at }
    }

    pub fn is_point(&self) -> bool {
        self.start == self.end
    }

    pub fn duration(&self) -> TimeDelta {
        self.end - self.start
    }
}

/// A UTC instant on the display timezone's wall clock, to the minute.
pub fn local(value: &DateTime<Utc>, timezone: DisplayTimezone) -> Option<NaiveDateTime> {
    let parts = to_display_parts(value, timezone);
    NaiveDate::from_ymd_opt(
        parts.year,
        u32::try_from(parts.month).ok()?,
        u32::try_from(parts.day).ok()?,
    )?
    .and_hms_opt(
        u32::try_from(parts.hour).ok()?,
        u32::try_from(parts.minute).ok()?,
        0,
    )
}

/// The UTC instant a wall-clock time stands for. `None` inside a
/// daylight-saving gap.
pub fn utc(value: NaiveDateTime, timezone: DisplayTimezone) -> Option<DateTime<Utc>> {
    use chrono::{Datelike, Timelike};
    from_display_parts(
        DateTimeParts {
            year: value.year(),
            month: value.month() as i32,
            day: value.day() as i32,
            hour: value.hour() as i32,
            minute: value.minute() as i32,
        },
        timezone,
    )
}

/// The span a task covers: start → due for a range task, otherwise the one
/// date it has. `None` for a task without dates.
///
/// A start is only read while the task is a range task, as the detail pane
/// shows it. A start after the due date is pulled back to it.
pub fn task_span(task: &TaskTree, timezone: DisplayTimezone) -> Option<Span> {
    let start = task
        .plan_start_date
        .filter(|_| task.is_range_date == Some(true))
        .and_then(|start| local(&start, timezone));
    let end = task.plan_end_date.and_then(|end| local(&end, timezone));
    match (start, end) {
        (Some(start), Some(end)) => Some(Span {
            start: start.min(end),
            end,
        }),
        (None, Some(at)) | (Some(at), None) => Some(Span::point(at)),
        (None, None) => None,
    }
}

/// How many future occurrences one repeating task may draw per view.
pub const MAX_FUTURE_OCCURRENCES: usize = 200;

/// The occurrences a repeating task has yet to reach that overlap
/// `[from, until)`, each as long as the task itself.
///
/// Only a task still open projects its series: a completed one has handed
/// its rule to the next occurrence, which projects it instead. Without a due
/// date there is no anchor to count from.
pub fn future_spans(
    task: &TaskTree,
    timezone: DisplayTimezone,
    from: NaiveDateTime,
    until: NaiveDateTime,
) -> Vec<Span> {
    let (Some(rule), Some(due)) = (task.recurrence_rule.as_ref(), task.plan_end_date) else {
        return Vec::new();
    };
    if task.status == TaskStatus::Completed {
        return Vec::new();
    }
    let Some(span) = task_span(task, timezone) else {
        return Vec::new();
    };
    let length = span.duration();

    let mut found = Vec::new();
    walk_occurrences(rule, &due, timezone, |occurrence| {
        let Some(end) = local(occurrence, timezone) else {
            return ControlFlow::Continue(());
        };
        let start = end - length;
        if start >= until {
            return ControlFlow::Break(());
        }
        if end >= from {
            found.push(Span { start, end });
            if found.len() >= MAX_FUTURE_OCCURRENCES {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    });
    found
}

#[cfg(test)]
mod tests {
    use chrono::{NaiveDate, TimeZone};
    use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
    use flequit_model::types::datetime_calendar_types::RecurrenceUnit;
    use flequit_model::types::id_types::{ProjectId, RecurrenceRuleId, TaskId, UserId};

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

    fn task(start: Option<DateTime<Utc>>, due: Option<DateTime<Utc>>, range: bool) -> TaskTree {
        let now = utc_at(1, 0, 0);
        TaskTree {
            id: TaskId::new(),
            project_id: ProjectId::new(),
            list_id: None,
            parent_task_id: None,
            title: "task".to_string(),
            description: None,
            status: TaskStatus::NotStarted,
            priority: 0,
            plan_start_date: start,
            plan_end_date: due,
            do_start_date: None,
            do_end_date: None,
            series_id: None,
            is_habit: false,
            is_range_date: Some(range),
            recurrence_rule: None,
            reminders: Vec::new(),
            assigned_user_ids: Vec::new(),
            order_index: 0,
            is_archived: false,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: UserId::new(),
            tag_ids: Vec::new(),
            sub_tasks: Vec::new(),
        }
    }

    #[test]
    fn a_task_spans_its_range_or_sits_on_its_one_date() {
        let tz = DisplayTimezone::Utc;
        let range = task(Some(utc_at(5, 9, 0)), Some(utc_at(5, 11, 30)), true);
        assert_eq!(
            task_span(&range, tz),
            Some(Span {
                start: at(5, 9, 0),
                end: at(5, 11, 30)
            })
        );

        // The start only counts while the task is a range task.
        let due_only = task(Some(utc_at(5, 9, 0)), Some(utc_at(5, 11, 30)), false);
        assert_eq!(task_span(&due_only, tz), Some(Span::point(at(5, 11, 30))));

        let start_only = task(Some(utc_at(5, 9, 0)), None, true);
        assert_eq!(task_span(&start_only, tz), Some(Span::point(at(5, 9, 0))));

        assert_eq!(task_span(&task(None, None, false), tz), None);

        // A start after the due date is pulled back to it.
        let backwards = task(Some(utc_at(6, 9, 0)), Some(utc_at(5, 9, 0)), true);
        assert_eq!(task_span(&backwards, tz), Some(Span::point(at(5, 9, 0))));
    }

    #[test]
    fn spans_are_read_on_the_display_clock() {
        let tokyo = DisplayTimezone::from_setting("Asia/Tokyo");
        let late = task(None, Some(utc_at(5, 20, 0)), false);
        assert_eq!(task_span(&late, tokyo), Some(Span::point(at(6, 5, 0))));
    }

    fn daily(mut task: TaskTree, max: Option<i32>) -> TaskTree {
        let now = utc_at(1, 0, 0);
        task.recurrence_rule = Some(RecurrenceRule {
            id: RecurrenceRuleId::new(),
            unit: RecurrenceUnit::Day,
            interval: 1,
            days_of_week: None,
            details: None,
            adjustment: None,
            end_date: None,
            max_occurrences: max,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: UserId::new(),
        });
        task
    }

    #[test]
    fn a_repeating_task_projects_the_occurrences_in_view() {
        let tz = DisplayTimezone::Utc;
        let meeting = daily(
            task(Some(utc_at(5, 9, 0)), Some(utc_at(5, 10, 0)), true),
            None,
        );
        let spans = future_spans(&meeting, tz, at(7, 0, 0), at(10, 0, 0));
        assert_eq!(
            spans,
            vec![
                Span {
                    start: at(7, 9, 0),
                    end: at(7, 10, 0)
                },
                Span {
                    start: at(8, 9, 0),
                    end: at(8, 10, 0)
                },
                Span {
                    start: at(9, 9, 0),
                    end: at(9, 10, 0)
                },
            ]
        );
    }

    #[test]
    fn a_finite_series_runs_out_and_a_completed_one_projects_nothing() {
        let tz = DisplayTimezone::Utc;
        // Three in all: the task itself and two more.
        let finite = daily(task(None, Some(utc_at(5, 10, 0)), false), Some(3));
        let spans = future_spans(&finite, tz, at(1, 0, 0), at(31, 0, 0));
        assert_eq!(
            spans,
            vec![Span::point(at(6, 10, 0)), Span::point(at(7, 10, 0))]
        );

        let mut done = daily(task(None, Some(utc_at(5, 10, 0)), false), None);
        done.status = TaskStatus::Completed;
        assert!(future_spans(&done, tz, at(1, 0, 0), at(31, 0, 0)).is_empty());
    }

    #[test]
    fn a_view_far_ahead_is_still_reached() {
        let tz = DisplayTimezone::Utc;
        let every_day = daily(task(None, Some(utc_at(5, 10, 0)), false), None);
        let from = at(5, 0, 0) + TimeDelta::days(400);
        let spans = future_spans(&every_day, tz, from, from + TimeDelta::days(1));
        assert_eq!(spans, vec![Span::point(from + TimeDelta::hours(10))]);
    }
}
