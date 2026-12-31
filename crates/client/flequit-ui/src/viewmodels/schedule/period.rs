//! Which days a calendar or Gantt view shows.

use chrono::{Datelike, Days, Months, NaiveDate, NaiveDateTime, NaiveTime, Weekday};

/// The unit a view steps by: what one press of "previous" or "next" moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    Month,
    Week,
    Day,
}

/// The weekday a week begins on, from the "week starts on" setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WeekStart {
    #[default]
    Sunday,
    Monday,
}

impl WeekStart {
    /// Reads the stored setting; anything but `monday` is Sunday, its default.
    pub fn from_setting(value: &str) -> Self {
        if value == "monday" {
            Self::Monday
        } else {
            Self::Sunday
        }
    }

    fn weekday(self) -> Weekday {
        match self {
            Self::Sunday => Weekday::Sun,
            Self::Monday => Weekday::Mon,
        }
    }
}

/// A run of whole days, `days` long, starting at `origin`'s midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub origin: NaiveDate,
    pub days: u32,
}

/// How many weeks the month grid always shows, so it never changes height.
const MONTH_GRID_WEEKS: u32 = 6;

impl Period {
    /// What the calendar shows around `anchor`: a six-week grid holding the
    /// month, the week, or the day.
    pub fn calendar(scale: Scale, anchor: NaiveDate, week_start: WeekStart) -> Self {
        match scale {
            Scale::Month => Self {
                origin: start_of_week(first_of_month(anchor), week_start),
                days: MONTH_GRID_WEEKS * 7,
            },
            Scale::Week => Self {
                origin: start_of_week(anchor, week_start),
                days: 7,
            },
            Scale::Day => Self {
                origin: anchor,
                days: 1,
            },
        }
    }

    /// What the Gantt chart shows around `anchor`: exactly the month, the
    /// week, or the day.
    pub fn gantt(scale: Scale, anchor: NaiveDate, week_start: WeekStart) -> Self {
        match scale {
            Scale::Month => {
                let first = first_of_month(anchor);
                let next = first + Months::new(1);
                Self {
                    origin: first,
                    days: u32::try_from((next - first).num_days()).unwrap_or(31),
                }
            }
            Scale::Week | Scale::Day => Self::calendar(scale, anchor, week_start),
        }
    }

    /// The midnight the period starts at. Offsets count from here.
    pub fn start(&self) -> NaiveDateTime {
        self.origin.and_time(NaiveTime::MIN)
    }

    /// The midnight after the last day.
    pub fn end(&self) -> NaiveDateTime {
        self.start() + Days::new(u64::from(self.days))
    }

    /// The days in order.
    pub fn dates(&self) -> impl Iterator<Item = NaiveDate> + '_ {
        (0..self.days).map(|day| self.origin + Days::new(u64::from(day)))
    }

    /// The period's length in minutes.
    pub fn minutes(&self) -> i64 {
        i64::from(self.days) * MINUTES_PER_DAY
    }
}

pub const MINUTES_PER_DAY: i64 = 24 * 60;

/// The anchor one step before (`delta < 0`) or after the current one.
pub fn step(scale: Scale, anchor: NaiveDate, delta: i32) -> NaiveDate {
    let count = delta.unsigned_abs();
    let moved = match scale {
        // Stepping from the first keeps "31 January + 1 month" in February.
        Scale::Month => {
            let first = first_of_month(anchor);
            if delta < 0 {
                first.checked_sub_months(Months::new(count))
            } else {
                first.checked_add_months(Months::new(count))
            }
        }
        Scale::Week => shift_days(anchor, delta, 7),
        Scale::Day => shift_days(anchor, delta, 1),
    };
    moved.unwrap_or(anchor)
}

fn shift_days(anchor: NaiveDate, delta: i32, length: u64) -> Option<NaiveDate> {
    let days = Days::new(u64::from(delta.unsigned_abs()) * length);
    if delta < 0 {
        anchor.checked_sub_days(days)
    } else {
        anchor.checked_add_days(days)
    }
}

fn first_of_month(date: NaiveDate) -> NaiveDate {
    date.with_day(1).unwrap_or(date)
}

fn start_of_week(date: NaiveDate, week_start: WeekStart) -> NaiveDate {
    let back = (7 + date.weekday().num_days_from_sunday()
        - week_start.weekday().num_days_from_sunday())
        % 7;
    date - Days::new(u64::from(back))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[test]
    fn a_week_starts_on_the_configured_weekday() {
        // 2026-10-24 is a Saturday.
        let saturday = date(2026, 10, 24);
        let sunday = Period::calendar(Scale::Week, saturday, WeekStart::Sunday);
        assert_eq!(sunday.origin, date(2026, 10, 18));
        assert_eq!(sunday.days, 7);
        let monday = Period::calendar(Scale::Week, saturday, WeekStart::Monday);
        assert_eq!(monday.origin, date(2026, 10, 19));

        // A Sunday is the first day of a Sunday week and the last of a Monday one.
        let on_sunday = date(2026, 10, 25);
        assert_eq!(
            Period::calendar(Scale::Week, on_sunday, WeekStart::Sunday).origin,
            on_sunday
        );
        assert_eq!(
            Period::calendar(Scale::Week, on_sunday, WeekStart::Monday).origin,
            date(2026, 10, 19)
        );
    }

    #[test]
    fn the_month_grid_is_six_weeks_from_the_week_holding_the_first() {
        // 2026-10-01 is a Thursday.
        let grid = Period::calendar(Scale::Month, date(2026, 10, 24), WeekStart::Sunday);
        assert_eq!(grid.origin, date(2026, 9, 27));
        assert_eq!(grid.days, 42);
        assert_eq!(grid.dates().last(), Some(date(2026, 11, 7)));
    }

    #[test]
    fn the_gantt_month_is_exactly_the_month() {
        let february = Period::gantt(Scale::Month, date(2028, 2, 10), WeekStart::Monday);
        assert_eq!(february.origin, date(2028, 2, 1));
        assert_eq!(february.days, 29);
        assert_eq!(february.minutes(), 29 * MINUTES_PER_DAY);
    }

    #[test]
    fn stepping_moves_by_the_scale() {
        assert_eq!(step(Scale::Month, date(2026, 1, 31), 1), date(2026, 2, 1));
        assert_eq!(step(Scale::Month, date(2026, 1, 31), -1), date(2025, 12, 1));
        assert_eq!(
            step(Scale::Week, date(2026, 10, 24), -1),
            date(2026, 10, 17)
        );
        assert_eq!(step(Scale::Day, date(2026, 12, 31), 1), date(2027, 1, 1));
    }
}
