//! Reading a repeating task's occurrences as a day-by-day habit record.
//!
//! Pure: it works on domain trees and the display timezone's calendar, and
//! knows nothing about Slint. `viewmodels/app/habit.rs` turns the results into
//! models (`docs/ja/develop/design/ui/page/main/habit.md`).
//!
//! There is no separate record: a day is done when an occurrence of the series
//! was completed on it.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use chrono::{DateTime, Days, NaiveDate, NaiveTime, Utc};
use flequit_model::models::task_projects::task::{Task, TaskTree};
use flequit_model::types::id_types::{TaskId, UserId};
use flequit_model::types::task_types::TaskStatus;

use crate::adapters::datetime::DisplayTimezone;
use crate::viewmodels::recurrence::occurrence::walk_occurrences;
use crate::viewmodels::schedule::span::{local, utc};

/// What a habit's day looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Nothing is planned, and nothing was done.
    Off,
    /// An occurrence falls on the day, and none was completed on it.
    Planned,
    /// An occurrence was completed on the day.
    Done,
}

/// Whether `task` is the one a habit's row stands for: the occurrence that
/// carries the rule. Completed occurrences have handed theirs on.
pub fn is_tracked(task: &TaskTree) -> bool {
    task.is_habit && task.is_root() && !task.deleted && task.recurrence_rule.is_some()
}

/// The days of one habit: when it was due, and when it was done.
#[derive(Debug, Default)]
pub struct HabitDays {
    planned: BTreeSet<NaiveDate>,
    /// The occurrence completed on each day, the last one when there are
    /// several, with the moment it was completed.
    done: BTreeMap<NaiveDate, (DateTime<Utc>, TaskId)>,
}

impl HabitDays {
    /// Reads the series `habit` carries on out of `tasks`, the top-level tasks
    /// of its project, planning ahead through `until`.
    pub fn read<'a>(
        habit: &TaskTree,
        tasks: impl Iterator<Item = &'a TaskTree>,
        timezone: DisplayTimezone,
        now: DateTime<Utc>,
        until: NaiveDate,
    ) -> Self {
        let day_of = |at: &DateTime<Utc>| local(at, timezone).map(|at| at.date());
        let mut days = Self::default();

        let series = habit.series();
        for task in tasks.filter(|task| {
            !task.deleted && task.series() == series && task.status == TaskStatus::Completed
        }) {
            // Completed before the moment was recorded: no day to put it on.
            let Some((finished, day)) = task
                .do_end_date
                .and_then(|at| day_of(&at).map(|day| (at, day)))
            else {
                continue;
            };
            // Done early, the occurrence counts for the day it was done and
            // leaves its due day free. Done late, its due day was missed.
            let due = task.plan_end_date.as_ref().and_then(day_of);
            days.planned
                .insert(due.filter(|due| *due < day).unwrap_or(day));
            let latest = days.done.entry(day).or_insert((finished, task.id));
            if latest.0 < finished {
                *latest = (finished, task.id);
            }
        }

        if habit.status != TaskStatus::Completed
            && let Some(rule) = &habit.recurrence_rule
        {
            // Without a due date the series has yet to start, so it is planned
            // from today on.
            let anchor = habit.plan_end_date.unwrap_or(now);
            days.planned.extend(day_of(&anchor));
            walk_occurrences(rule, &anchor, timezone, |occurrence| {
                match day_of(occurrence) {
                    Some(day) if day > until => return ControlFlow::Break(()),
                    Some(day) => {
                        days.planned.insert(day);
                    }
                    None => {}
                }
                ControlFlow::Continue(())
            });
        }
        days
    }

    pub fn mark(&self, day: NaiveDate) -> Mark {
        if self.done.contains_key(&day) {
            Mark::Done
        } else if self.planned.contains(&day) {
            Mark::Planned
        } else {
            Mark::Off
        }
    }

    /// The occurrence completed on `day`.
    pub fn record(&self, day: NaiveDate) -> Option<TaskId> {
        self.done.get(&day).map(|(_, id)| *id)
    }

    /// How many of `days` are done, and how many were planned.
    pub fn tally(&self, days: impl Iterator<Item = NaiveDate>) -> (usize, usize) {
        days.fold((0, 0), |(done, planned), day| {
            (
                done + usize::from(self.done.contains_key(&day)),
                planned + usize::from(self.planned.contains(&day)),
            )
        })
    }

    /// How many days in a row are done, counted back from `today`.
    ///
    /// Days with nothing planned are passed over, and today does not break the
    /// run while it is still open.
    pub fn streak(&self, today: NaiveDate) -> usize {
        let Some(&first) = self.done.keys().next() else {
            return 0;
        };
        let mut count = 0;
        let mut day = today;
        while day >= first {
            match self.mark(day) {
                Mark::Done => count += 1,
                Mark::Planned if day != today => break,
                Mark::Planned | Mark::Off => {}
            }
            let Some(previous) = day.checked_sub_days(Days::new(1)) else {
                break;
            };
            day = previous;
        }
        count
    }
}

/// A completed occurrence of `habit` for a past `day` that was not ticked then.
///
/// It is due at the habit's usual time on that day, and completed at noon: the
/// time of day is not known, and noon stays on the same day in most timezones.
/// It carries no rule, no reminders and no subtasks, and the habit itself does
/// not move on. `None` when noon does not exist on the day.
pub fn past_record(
    habit: &TaskTree,
    day: NaiveDate,
    timezone: DisplayTimezone,
    now: DateTime<Utc>,
    order_index: i32,
    user_id: UserId,
) -> Option<Task> {
    let noon = utc(day.and_time(NaiveTime::from_hms_opt(12, 0, 0)?), timezone)?;
    let due = habit.plan_end_date.map(|due| {
        local(&due, timezone)
            .and_then(|at| utc(day.and_time(at.time()), timezone))
            .unwrap_or(noon)
    });
    let start = habit
        .plan_start_date
        .zip(habit.plan_end_date.zip(due))
        .map(|(start, (habit_due, due))| start + (due - habit_due));

    Some(Task {
        id: TaskId::new(),
        project_id: habit.project_id,
        list_id: habit.list_id,
        parent_task_id: None,
        title: habit.title.clone(),
        description: habit.description.clone(),
        status: TaskStatus::Completed,
        priority: habit.priority,
        plan_start_date: start,
        plan_end_date: due,
        do_start_date: None,
        do_end_date: Some(noon),
        series_id: Some(habit.series()),
        is_habit: true,
        is_range_date: habit.is_range_date,
        recurrence_rule: None,
        reminders: Vec::new(),
        order_index,
        is_archived: false,
        assigned_user_ids: habit.assigned_user_ids.clone(),
        tag_ids: habit.tag_ids.clone(),
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: user_id,
    })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
    use flequit_model::types::datetime_calendar_types::{DayOfWeek, RecurrenceUnit};
    use flequit_model::types::id_types::{ProjectId, RecurrenceRuleId};

    use super::Mark::{Done, Off, Planned};
    use super::*;

    const TZ: DisplayTimezone = DisplayTimezone::Utc;

    // December 2026: the 14th is a Monday.
    fn day(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
    }

    fn rule(unit: RecurrenceUnit, weekdays: Option<Vec<DayOfWeek>>) -> RecurrenceRule {
        RecurrenceRule {
            id: RecurrenceRuleId::new(),
            unit,
            interval: 1,
            days_of_week: weekdays,
            details: None,
            adjustment: None,
            end_date: None,
            max_occurrences: None,
            created_at: at(1, 0),
            updated_at: at(1, 0),
            deleted: false,
            updated_by: UserId::new(),
        }
    }

    /// The occurrence of a habit that is still open.
    fn habit(due: Option<DateTime<Utc>>, rule: RecurrenceRule) -> TaskTree {
        TaskTree {
            id: TaskId::new(),
            project_id: ProjectId::new(),
            list_id: None,
            parent_task_id: None,
            title: "Run".to_string(),
            description: None,
            status: TaskStatus::NotStarted,
            priority: 2,
            plan_start_date: None,
            plan_end_date: due,
            do_start_date: None,
            do_end_date: None,
            series_id: Some(TaskId::new()),
            is_habit: true,
            is_range_date: None,
            recurrence_rule: Some(rule),
            reminders: Vec::new(),
            assigned_user_ids: Vec::new(),
            order_index: 0,
            is_archived: false,
            created_at: at(1, 0),
            updated_at: at(1, 0),
            deleted: false,
            updated_by: UserId::new(),
            sub_tasks: Vec::new(),
            tag_ids: Vec::new(),
        }
    }

    /// An occurrence of the same series, due and completed then.
    fn completed(habit: &TaskTree, due: DateTime<Utc>, finished: DateTime<Utc>) -> TaskTree {
        TaskTree {
            id: TaskId::new(),
            status: TaskStatus::Completed,
            plan_end_date: Some(due),
            do_end_date: Some(finished),
            recurrence_rule: None,
            ..habit.clone()
        }
    }

    fn read(habit: &TaskTree, past: &[TaskTree], today: u32, until: u32) -> HabitDays {
        let tasks = past.iter().chain(std::iter::once(habit));
        HabitDays::read(habit, tasks, TZ, at(today, 15), day(until))
    }

    fn marks(days: &HabitDays, range: std::ops::RangeInclusive<u32>) -> Vec<Mark> {
        range.map(|d| days.mark(day(d))).collect()
    }

    #[test]
    fn only_the_open_end_of_a_repeating_task_is_tracked() {
        let open = habit(Some(at(16, 9)), rule(RecurrenceUnit::Day, None));
        assert!(is_tracked(&open));
        assert!(!is_tracked(&completed(&open, at(15, 9), at(15, 9))));
        assert!(!is_tracked(&TaskTree {
            is_habit: false,
            ..open.clone()
        }));
        assert!(!is_tracked(&TaskTree {
            deleted: true,
            ..open
        }));
    }

    #[test]
    fn a_daily_habit_is_planned_every_day_and_done_where_it_was_completed() {
        let open = habit(Some(at(17, 9)), rule(RecurrenceUnit::Day, None));
        let past = [
            completed(&open, at(14, 9), at(14, 20)),
            completed(&open, at(16, 9), at(16, 20)),
            // Another task completed the day between is not this habit's record.
            TaskTree {
                series_id: None,
                ..completed(&open, at(15, 9), at(15, 20))
            },
        ];
        let days = read(&open, &past, 17, 20);

        assert_eq!(
            marks(&days, 13..=20),
            [Off, Done, Off, Done, Planned, Planned, Planned, Planned]
        );
        assert_eq!(days.tally((14..=20).map(day)), (2, 6));
        assert_eq!(days.record(day(16)), Some(past[1].id));
        assert_eq!(days.record(day(15)), None);
    }

    #[test]
    fn the_first_occurrence_belongs_to_the_series_it_started() {
        let open = habit(Some(at(15, 9)), rule(RecurrenceUnit::Day, None));
        let first = TaskTree {
            id: open.series(),
            series_id: None,
            ..completed(&open, at(14, 9), at(14, 9))
        };
        assert_eq!(read(&open, &[first], 15, 20).mark(day(14)), Done);
    }

    #[test]
    fn days_off_are_not_planned() {
        let weekly = rule(
            RecurrenceUnit::Week,
            Some(vec![DayOfWeek::Monday, DayOfWeek::Thursday]),
        );
        let open = habit(Some(at(17, 9)), weekly);
        let past = [completed(&open, at(14, 9), at(14, 9))];
        let days = read(&open, &past, 16, 20);

        assert_eq!(
            marks(&days, 14..=20),
            [Done, Off, Off, Planned, Off, Off, Off]
        );
        // Tuesday and Wednesday had nothing planned, so the run goes on.
        assert_eq!(days.streak(day(16)), 1);
    }

    #[test]
    fn an_early_completion_moves_the_planned_day_and_a_late_one_misses_it() {
        let open = habit(Some(at(23, 9)), rule(RecurrenceUnit::Week, None));
        let early = read(&open, &[completed(&open, at(16, 9), at(15, 9))], 17, 20);
        assert_eq!(early.mark(day(15)), Done);
        assert_eq!(early.mark(day(16)), Off);
        assert_eq!(early.streak(day(17)), 1);

        let late = read(&open, &[completed(&open, at(16, 9), at(17, 9))], 17, 20);
        assert_eq!(late.mark(day(16)), Planned);
        assert_eq!(late.mark(day(17)), Done);
        assert_eq!(late.tally((14..=20).map(day)), (1, 1));
    }

    #[test]
    fn the_run_waits_for_today_and_breaks_on_a_missed_day() {
        let open = habit(Some(at(17, 9)), rule(RecurrenceUnit::Day, None));
        let past = [14, 15, 16].map(|d| completed(&open, at(d, 9), at(d, 9)));

        // Today (the 17th) is still open.
        assert_eq!(read(&open, &past, 17, 20).streak(day(17)), 3);
        // Nothing was done on the 17th and the 18th.
        assert_eq!(read(&open, &past, 19, 20).streak(day(19)), 0);
        assert_eq!(read(&open, &[], 17, 20).streak(day(17)), 0);
    }

    #[test]
    fn the_day_is_read_on_the_display_clock() {
        let tokyo = DisplayTimezone::from_setting("Asia/Tokyo");
        let open = habit(Some(at(17, 9)), rule(RecurrenceUnit::Day, None));
        // 20:00 UTC on the 14th is already the 15th in Tokyo.
        let past = [completed(&open, at(14, 20), at(14, 20))];
        let days = HabitDays::read(&open, past.iter(), tokyo, at(17, 0), day(20));
        assert_eq!(days.mark(day(14)), Off);
        assert_eq!(days.mark(day(15)), Done);
    }

    #[test]
    fn a_habit_without_a_due_date_is_planned_from_today() {
        let open = habit(None, rule(RecurrenceUnit::Day, None));
        let days = read(&open, &[], 17, 18);
        assert_eq!(marks(&days, 16..=18), [Off, Planned, Planned]);
    }

    #[test]
    fn a_habit_whose_series_ended_plans_nothing_more() {
        let mut open = habit(Some(at(16, 9)), rule(RecurrenceUnit::Day, None));
        open.status = TaskStatus::Completed;
        open.do_end_date = Some(at(16, 10));
        let days = read(&open, &[], 17, 20);
        assert_eq!(marks(&days, 16..=18), [Done, Off, Off]);
    }

    #[test]
    fn a_past_record_is_a_completed_occurrence_on_that_day() {
        let mut open = habit(Some(at(17, 9)), rule(RecurrenceUnit::Day, None));
        open.plan_start_date = Some(at(17, 8));
        open.is_range_date = Some(true);
        open.reminders = vec![at(17, 8)];
        let record = past_record(&open, day(15), TZ, at(17, 15), 7, UserId::new()).unwrap();

        assert_ne!(record.id, open.id);
        assert_eq!(record.series(), open.series());
        assert_eq!(record.status, TaskStatus::Completed);
        assert_eq!(record.plan_start_date, Some(at(15, 8)));
        assert_eq!(record.plan_end_date, Some(at(15, 9)));
        assert_eq!(record.do_end_date, Some(at(15, 12)));
        assert!(record.is_habit && record.recurrence_rule.is_none());
        assert!(record.reminders.is_empty());
        assert_eq!(record.order_index, 7);
    }
}
