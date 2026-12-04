//! Placing spans on the calendar's days.

use chrono::{Days, NaiveDateTime, NaiveTime};

use super::period::{MINUTES_PER_DAY, Period};
use super::span::Span;

/// How long a block is drawn at least, so a point is still something to grab.
/// Overlaps are worked out on what is drawn.
pub const MIN_BLOCK_MINUTES: i64 = 30;

/// The part of one span that falls on one day of a week or day view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalendarSegment {
    /// Which span, by position in the input.
    pub item: usize,
    /// Which day of the period.
    pub column: u32,
    /// Minutes since that day's midnight, `0..=1440`.
    pub start_minute: i64,
    pub end_minute: i64,
    /// The span starts on this day: its start can be dragged here.
    pub first: bool,
    /// The span ends on this day: its end can be dragged here.
    pub last: bool,
    /// Side by side with the segments it overlaps: which of `lanes` it takes.
    pub lane: u32,
    pub lanes: u32,
}

/// Splits each span at midnight into the days of `period` it covers, and
/// lines up segments that overlap on a day side by side.
pub fn week_segments(spans: &[Span], period: &Period) -> Vec<CalendarSegment> {
    let mut segments = Vec::new();
    for (column, date) in period.dates().enumerate() {
        let day_start = date.and_time(NaiveTime::MIN);
        let day_end = day_start + Days::new(1);
        let column = u32::try_from(column).unwrap_or(u32::MAX);
        let mut day: Vec<CalendarSegment> = spans
            .iter()
            .enumerate()
            .filter(|(_, span)| on_day(span, day_start, day_end))
            .map(|(item, span)| CalendarSegment {
                item,
                column,
                start_minute: minutes_into(day_start, span.start.max(day_start)),
                end_minute: minutes_into(day_start, span.end.min(day_end)),
                first: span.start >= day_start,
                last: span.end <= day_end,
                lane: 0,
                lanes: 1,
            })
            .collect();
        assign_lanes(&mut day);
        segments.extend(day);
    }
    segments
}

/// For each day of `period`, the spans touching it, earliest first.
pub fn month_cells(spans: &[Span], period: &Period) -> Vec<Vec<usize>> {
    period
        .dates()
        .map(|date| {
            let day_start = date.and_time(NaiveTime::MIN);
            let day_end = day_start + Days::new(1);
            let mut items: Vec<usize> = spans
                .iter()
                .enumerate()
                .filter(|(_, span)| on_day(span, day_start, day_end))
                .map(|(item, _)| item)
                .collect();
            items.sort_by_key(|&item| spans[item].start.max(day_start));
            items
        })
        .collect()
}

/// A point belongs to the day it is on; a range to every day it reaches
/// into, but not to the day it ends on at midnight.
fn on_day(span: &Span, day_start: NaiveDateTime, day_end: NaiveDateTime) -> bool {
    if span.is_point() {
        span.start >= day_start && span.start < day_end
    } else {
        span.start < day_end && span.end > day_start
    }
}

fn minutes_into(day_start: NaiveDateTime, at: NaiveDateTime) -> i64 {
    (at - day_start).num_minutes().clamp(0, MINUTES_PER_DAY)
}

/// Gives every segment of one day the leftmost lane free when it starts.
///
/// Segments chained by overlaps form a group, and every segment of a group
/// shares its width, so blocks in a busy stretch line up.
fn assign_lanes(day: &mut [CalendarSegment]) {
    let drawn_end = |segment: &CalendarSegment| {
        segment
            .end_minute
            .max(segment.start_minute + MIN_BLOCK_MINUTES)
    };
    let mut order: Vec<usize> = (0..day.len()).collect();
    order.sort_by_key(|&at| (day[at].start_minute, std::cmp::Reverse(drawn_end(&day[at]))));

    let mut group: Vec<usize> = Vec::new();
    let mut lane_ends: Vec<i64> = Vec::new();
    let mut group_end = i64::MIN;
    for at in order {
        if day[at].start_minute >= group_end && !group.is_empty() {
            close_group(day, &group, lane_ends.len());
            group.clear();
            lane_ends.clear();
        }
        let lane = match lane_ends
            .iter()
            .position(|&end| end <= day[at].start_minute)
        {
            Some(lane) => lane,
            None => {
                lane_ends.push(i64::MIN);
                lane_ends.len() - 1
            }
        };
        lane_ends[lane] = drawn_end(&day[at]);
        day[at].lane = u32::try_from(lane).unwrap_or(u32::MAX);
        group_end = group_end.max(drawn_end(&day[at]));
        group.push(at);
    }
    close_group(day, &group, lane_ends.len());
}

fn close_group(day: &mut [CalendarSegment], group: &[usize], lanes: usize) {
    let lanes = u32::try_from(lanes.max(1)).unwrap_or(u32::MAX);
    for &at in group {
        day[at].lanes = lanes;
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::super::period::{Scale, WeekStart};
    use super::*;

    fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 10, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    fn span(start: NaiveDateTime, end: NaiveDateTime) -> Span {
        Span { start, end }
    }

    fn week() -> Period {
        // Sunday 18 – Saturday 24 October.
        Period::calendar(
            Scale::Week,
            NaiveDate::from_ymd_opt(2026, 10, 20).unwrap(),
            WeekStart::Sunday,
        )
    }

    #[test]
    fn a_span_over_midnight_is_cut_into_days() {
        let segments = week_segments(&[span(at(19, 22, 0), at(21, 2, 0))], &week());
        let cut: Vec<_> = segments
            .iter()
            .map(|s| (s.column, s.start_minute, s.end_minute, s.first, s.last))
            .collect();
        assert_eq!(
            cut,
            vec![
                (1, 22 * 60, 24 * 60, true, false),
                (2, 0, 24 * 60, false, false),
                (3, 0, 2 * 60, false, true),
            ]
        );
    }

    #[test]
    fn a_span_ending_at_midnight_does_not_reach_the_next_day() {
        let segments = week_segments(&[span(at(19, 22, 0), at(20, 0, 0))], &week());
        assert_eq!(segments.len(), 1);
        assert!(segments[0].last);
        assert_eq!(segments[0].end_minute, 24 * 60);
    }

    #[test]
    fn a_point_sits_on_its_day_and_spans_outside_the_week_are_left_out() {
        let segments = week_segments(
            &[
                Span::point(at(20, 0, 0)),
                span(at(10, 9, 0), at(11, 9, 0)),
                Span::point(at(25, 0, 0)),
            ],
            &week(),
        );
        assert_eq!(segments.len(), 1);
        assert_eq!((segments[0].item, segments[0].column), (0, 2));
        assert_eq!((segments[0].start_minute, segments[0].end_minute), (0, 0));
    }

    #[test]
    fn overlapping_segments_share_the_width_of_their_group() {
        let spans = [
            span(at(20, 9, 0), at(20, 11, 0)),
            span(at(20, 10, 0), at(20, 12, 0)),
            span(at(20, 11, 0), at(20, 13, 0)),
            // A group of its own with the point below: a point still takes
            // its drawn half hour.
            span(at(20, 15, 0), at(20, 16, 0)),
            Span::point(at(20, 15, 10)),
        ];
        let segments = week_segments(&spans, &week());
        let lanes: Vec<_> = segments.iter().map(|s| (s.item, s.lane, s.lanes)).collect();
        assert_eq!(
            lanes,
            vec![(0, 0, 2), (1, 1, 2), (2, 0, 2), (3, 0, 2), (4, 1, 2)]
        );
    }

    #[test]
    fn month_cells_list_what_touches_each_day_earliest_first() {
        let month = Period::calendar(
            Scale::Month,
            NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            WeekStart::Sunday,
        );
        let spans = [
            Span::point(at(20, 15, 0)),
            span(at(19, 9, 0), at(21, 9, 0)),
            Span::point(at(20, 8, 0)),
        ];
        let cells = month_cells(&spans, &month);
        // The grid starts on Sunday 27 September.
        let day = |d: u32| (d + 3) as usize;
        assert_eq!(cells[day(19)], vec![1]);
        assert_eq!(cells[day(20)], vec![1, 2, 0]);
        assert_eq!(cells[day(21)], vec![1]);
        assert!(cells[day(22)].is_empty());
    }
}
