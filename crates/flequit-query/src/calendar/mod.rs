//! Turning tasks into a calendar other apps can subscribe to.
//!
//! Pure: which events a task gives, how they are written as iCalendar, and
//! what the file is called. The app writes the result to a file and the
//! sync server hands it out (`docs/ja/develop/design/data/calendar-export.md`,
//! `calendar-delivery.md`).

mod ical;

use chrono::{DateTime, NaiveTime, TimeDelta, Utc};
use flequit_model::models::task_projects::task::TaskTree;
use flequit_model::types::task_types::TaskStatus;

pub use ical::render;

use crate::datetime::DisplayTimezone;
use crate::search::eval::EvalContext;
use crate::search::resolve::NameIndex;
use crate::span::future_spans;
use crate::span::{local, utc};
use crate::tasks::Library;

/// How long a task stays in the calendar after it ended.
const PAST_DAYS: i64 = 365;
/// How far ahead the occurrences of a repeating task are worked out.
const FUTURE_DAYS: i64 = 365;

/// Longest file name made from a calendar's name, in bytes, so the extension
/// and a number still fit the 255 every file system allows.
const MAX_STEM_BYTES: usize = 200;

/// One entry of the calendar. `start == end` is a moment, such as a due date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub uid: String,
    pub summary: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub cancelled: bool,
}

/// The events of the tasks the stored query finds, in a fixed order. `None`
/// when the query cannot be read.
pub fn events_for(
    library: &Library<'_>,
    query: &str,
    index: &NameIndex,
    context: &EvalContext,
) -> Option<Vec<Event>> {
    let mut events: Vec<Event> = library
        .find(query, index, context)?
        .into_iter()
        .flat_map(|(task, parent)| events_of(task, parent, context.timezone, &context.now))
        .collect();
    events.sort_by(|a, b| (a.start, &a.uid).cmp(&(b.start, &b.uid)));
    Some(events)
}

/// The events of `task`: its own dates, then the occurrences it has yet to
/// reach. Empty for a task without dates.
pub fn events_of(
    task: &TaskTree,
    parent: Option<&TaskTree>,
    timezone: DisplayTimezone,
    now: &DateTime<Utc>,
) -> Vec<Event> {
    let Some((start, end)) = dates(task) else {
        return Vec::new();
    };
    let mut summary = match parent {
        Some(parent) => format!("{} ({})", task.title, parent.title),
        None => task.title.clone(),
    };
    if task.status == TaskStatus::Completed {
        summary.insert_str(0, "✓ ");
    }
    let event = |uid: String, start, end| Event {
        uid,
        summary: summary.clone(),
        start,
        end,
        updated_at: task.updated_at,
        cancelled: task.status == TaskStatus::Cancelled,
    };

    let mut events = Vec::new();
    if end >= *now - TimeDelta::days(PAST_DAYS) {
        events.push(event(format!("{}@flequit", task.id), start, end));
    }
    let Some(today) = local(now, timezone).map(|now| now.date().and_time(NaiveTime::MIN)) else {
        return events;
    };
    let until = today + TimeDelta::days(FUTURE_DAYS);
    events.extend(
        future_spans(task, timezone, today, until)
            .into_iter()
            .filter_map(|span| {
                let next_end = utc(span.end, timezone)?;
                Some(event(
                    format!("{}-{}@flequit", task.id, ical::utc_stamp(&next_end)),
                    next_end - (end - start),
                    next_end,
                ))
            }),
    );
    events
}

/// The same reading of a task's dates as `schedule::task_span`, kept in UTC so
/// no wall-clock time a clock change repeats or skips is involved.
fn dates(task: &TaskTree) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let start = task
        .plan_start_date
        .filter(|_| task.is_range_date == Some(true));
    match (start, task.plan_end_date) {
        (Some(start), Some(end)) => Some((start.min(end), end)),
        (None, Some(at)) | (Some(at), None) => Some((at, at)),
        (None, None) => None,
    }
}

/// The file name for a calendar called `name`; `attempt` numbers it when
/// earlier ones are taken (0: no number).
pub fn file_name(name: &str, attempt: usize) -> String {
    let mut stem = String::new();
    for ch in name.trim().chars() {
        if stem.len() + ch.len_utf8() > MAX_STEM_BYTES {
            break;
        }
        stem.push(if ch.is_control() || r#"<>:"/\|?*"#.contains(ch) {
            '_'
        } else {
            ch
        });
    }
    let stem = stem.trim_matches(|ch: char| ch == '.' || ch.is_whitespace());
    let stem = if stem.is_empty() { "calendar" } else { stem };
    let reserved = if is_reserved(stem) { "_" } else { "" };
    match attempt {
        0 => format!("{reserved}{stem}.ics"),
        attempt => format!("{reserved}{stem} ({}).ics", attempt + 1),
    }
}

/// Names Windows keeps for devices, whatever follows the first dot.
fn is_reserved(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem).trim_end();
    let base = base.to_ascii_uppercase();
    let numbered = |prefix: &str| {
        base.strip_prefix(prefix)
            .is_some_and(|rest| rest.len() == 1 && rest.chars().all(|ch| ch.is_ascii_digit()))
    };
    matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
    use flequit_model::types::datetime_calendar_types::RecurrenceUnit;
    use flequit_model::types::id_types::{ProjectId, RecurrenceRuleId, TaskId, UserId};
    use pretty_assertions::assert_eq;

    use super::*;

    fn at(month: u32, day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, month, day, hour, 0, 0).unwrap()
    }

    fn now() -> DateTime<Utc> {
        at(3, 1, 12)
    }

    fn task(title: &str) -> TaskTree {
        TaskTree {
            id: TaskId::new(),
            project_id: ProjectId::new(),
            list_id: None,
            parent_task_id: None,
            title: title.to_string(),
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
            order_index: 0,
            is_archived: false,
            created_at: now(),
            updated_at: now(),
            deleted: false,
            updated_by: UserId::new(),
            tag_ids: Vec::new(),
            sub_tasks: Vec::new(),
        }
    }

    fn weekly() -> RecurrenceRule {
        RecurrenceRule {
            id: RecurrenceRuleId::new(),
            unit: RecurrenceUnit::Week,
            interval: 1,
            days_of_week: None,
            details: None,
            adjustment: None,
            end_date: None,
            max_occurrences: None,
            created_at: now(),
            updated_at: now(),
            deleted: false,
            updated_by: UserId::new(),
        }
    }

    fn events(task: &TaskTree) -> Vec<Event> {
        events_of(task, None, DisplayTimezone::Utc, &now())
    }

    #[test]
    fn a_due_date_is_a_moment_and_a_range_has_a_length() {
        let mut task = task("Review");
        assert!(events(&task).is_empty(), "no dates, no event");

        task.plan_end_date = Some(at(3, 5, 17));
        task.plan_start_date = Some(at(3, 5, 9));
        let found = events(&task);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].start, found[0].end), (at(3, 5, 17), at(3, 5, 17)));
        assert_eq!(found[0].uid, format!("{}@flequit", task.id));

        task.is_range_date = Some(true);
        let found = events(&task);
        assert_eq!((found[0].start, found[0].end), (at(3, 5, 9), at(3, 5, 17)));
    }

    #[test]
    fn the_title_tells_the_parent_and_that_it_is_done() {
        let parent = task("Trip");
        let mut task = task("Pack");
        task.plan_end_date = Some(at(3, 5, 17));
        task.status = TaskStatus::Completed;
        let found = events_of(&task, Some(&parent), DisplayTimezone::Utc, &now());
        assert_eq!(found[0].summary, "✓ Pack (Trip)");
    }

    #[test]
    fn a_repeating_task_gives_its_coming_occurrences_with_their_own_ids() {
        let mut task = task("Standup");
        task.is_range_date = Some(true);
        task.plan_start_date = Some(at(2, 20, 9));
        task.plan_end_date = Some(at(2, 20, 10));
        task.recurrence_rule = Some(weekly());
        let found = events(&task);
        // Its own date, then from today on: the missed 27 February is left out.
        assert_eq!(found[0].start, at(2, 20, 9));
        assert_eq!((found[1].start, found[1].end), (at(3, 6, 9), at(3, 6, 10)));
        assert_eq!(
            found[1].uid,
            format!("{}-20260306T100000Z@flequit", task.id)
        );
        assert!(found.last().unwrap().end <= now() + TimeDelta::days(FUTURE_DAYS));

        task.status = TaskStatus::Completed;
        assert_eq!(events(&task).len(), 1, "the next task carries the series");
    }

    #[test]
    fn tasks_long_past_are_left_out() {
        let mut task = task("Old");
        task.plan_end_date = Some(now() - TimeDelta::days(PAST_DAYS + 1));
        assert!(events(&task).is_empty());
    }

    #[test]
    fn file_names_are_safe_on_every_system() {
        assert_eq!(file_name("仕事", 0), "仕事.ics");
        assert_eq!(file_name("Work", 1), "Work (2).ics");
        assert_eq!(file_name("../a:b?", 0), "_a_b_.ics");
        assert_eq!(file_name(" . ", 0), "calendar.ics");
        assert_eq!(file_name("con", 0), "_con.ics");
        assert_eq!(file_name("LPT1.old", 0), "_LPT1.old.ics");
        assert!(file_name(&"あ".repeat(300), 9).len() <= 255);
    }
}
