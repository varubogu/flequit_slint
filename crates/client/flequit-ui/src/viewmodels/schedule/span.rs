//! Where a drag moves a task in time.

use chrono::{NaiveDateTime, TimeDelta};
pub use flequit_query::span::{Span, future_spans, local, task_span, utc};

/// Minutes from `start` (a view's first midnight) to `at`.
pub fn offset_of(start: NaiveDateTime, at: NaiveDateTime) -> i64 {
    (at - start).num_minutes()
}

/// The wall-clock time `offset` minutes after `start`.
pub fn time_at(start: NaiveDateTime, offset: i64) -> NaiveDateTime {
    start + TimeDelta::minutes(offset)
}

/// Rounds `minutes` to the nearest multiple of `step`, halves away from zero
/// as the view's `Math.round` does, so a drop lands where it was drawn.
pub fn snap(minutes: i64, step: i64) -> i64 {
    if step <= 1 {
        return minutes;
    }
    ((minutes as f64) / (step as f64)).round() as i64 * step
}

/// Which part of a task a drag takes hold of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// The middle: both ends move together.
    Move,
    Start,
    End,
}

/// The dates a drag leaves a task with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// Still a task with only a due date.
    Due(NaiveDateTime),
    /// A range task, possibly one that only became one now.
    Range {
        start: NaiveDateTime,
        end: NaiveDateTime,
    },
}

/// Where dropping `edge` of a task at `offset` (minutes from `view_start`)
/// leaves it, rounded to `step`. `None` when nothing changes.
///
/// A task with one date is a point: moving it keeps it one, while pulling one
/// of its edges apart makes it a range task. Neither edge can pass the other;
/// it stops where the other one is.
pub fn reschedule(
    span: &Span,
    is_range: bool,
    view_start: NaiveDateTime,
    edge: Edge,
    offset: i64,
    step: i64,
) -> Option<Moved> {
    let start = offset_of(view_start, span.start);
    let end = offset_of(view_start, span.end);
    let target = snap(offset, step);
    let (new_start, new_end) = match edge {
        Edge::Move => (target, target + (end - start)),
        Edge::Start => (target.min(end), end),
        Edge::End => (start, target.max(start)),
    };
    if new_start == start && new_end == end {
        return None;
    }
    let new_start = time_at(view_start, new_start);
    let new_end = time_at(view_start, new_end);
    Some(if !is_range && new_start == new_end {
        Moved::Due(new_end)
    } else {
        Moved::Range {
            start: new_start,
            end: new_end,
        }
    })
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;

    fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 10, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    #[test]
    fn snapping_rounds_to_the_nearest_step() {
        assert_eq!(snap(607, 15), 600);
        assert_eq!(snap(608, 15), 615);
        assert_eq!(snap(-8, 15), -15);
        assert_eq!(snap(-7, 15), 0);
        assert_eq!(snap(1234, 1), 1234);
    }

    #[test]
    fn moving_keeps_the_length_and_rounds_the_start() {
        let start = at(5, 0, 0);
        let span = Span {
            start: at(5, 10, 7),
            end: at(5, 10, 52),
        };
        // Dragged down about a quarter of an hour.
        let moved = reschedule(&span, true, start, Edge::Move, 10 * 60 + 22, 15);
        assert_eq!(
            moved,
            Some(Moved::Range {
                start: at(5, 10, 15),
                end: at(5, 11, 0)
            })
        );
        // Into the next day's column.
        let moved = reschedule(&span, true, start, Edge::Move, 24 * 60 + 9 * 60, 15);
        assert_eq!(
            moved,
            Some(Moved::Range {
                start: at(6, 9, 0),
                end: at(6, 9, 45)
            })
        );
    }

    #[test]
    fn an_edge_stops_at_the_other_one() {
        let start = at(5, 0, 0);
        let span = Span {
            start: at(5, 9, 0),
            end: at(5, 10, 0),
        };
        assert_eq!(
            reschedule(&span, true, start, Edge::Start, 11 * 60, 30),
            Some(Moved::Range {
                start: at(5, 10, 0),
                end: at(5, 10, 0)
            })
        );
        assert_eq!(
            reschedule(&span, true, start, Edge::End, 8 * 60, 30),
            Some(Moved::Range {
                start: at(5, 9, 0),
                end: at(5, 9, 0)
            })
        );
        assert_eq!(
            reschedule(&span, true, start, Edge::End, 12 * 60 + 10, 30),
            Some(Moved::Range {
                start: at(5, 9, 0),
                end: at(5, 12, 0)
            })
        );
    }

    #[test]
    fn a_due_date_stays_one_until_an_edge_pulls_it_apart() {
        let start = at(5, 0, 0);
        let due = Span::point(at(5, 17, 0));
        assert_eq!(
            reschedule(&due, false, start, Edge::Move, 18 * 60 + 5, 10),
            Some(Moved::Due(at(5, 18, 10)))
        );
        assert_eq!(
            reschedule(&due, false, start, Edge::Start, 15 * 60, 10),
            Some(Moved::Range {
                start: at(5, 15, 0),
                end: at(5, 17, 0)
            })
        );
        // Pushing the start past the due date only stops at it.
        assert_eq!(
            reschedule(&due, false, start, Edge::Start, 18 * 60, 10),
            None
        );
    }

    #[test]
    fn a_drop_where_it_started_changes_nothing() {
        let start = at(5, 0, 0);
        let span = Span {
            start: at(5, 9, 0),
            end: at(5, 10, 0),
        };
        assert_eq!(
            reschedule(&span, true, start, Edge::Move, 9 * 60 + 3, 15),
            None
        );
    }
}
