//! The calendar of the display timezone.
//!
//! Domain values are always UTC. The timezone is always an explicit argument
//! rather than an ambient default.

use std::str::FromStr;

use chrono::{DateTime, Datelike, Days, Local, LocalResult, Offset, TimeZone, Timelike, Utc};
use chrono_tz::Tz;

/// Calendar fields shown by the date and time pickers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTimeParts {
    pub year: i32,
    pub month: i32,
    pub day: i32,
    pub hour: i32,
    pub minute: i32,
}

/// How to render a timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayTimezone {
    /// Whatever the operating system reports.
    System,
    /// Always UTC. Used in tests and for diagnostics.
    Utc,
    Named(Tz),
}

impl DisplayTimezone {
    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "" | "system" => Self::System,
            "UTC" | "GMT" => Self::Utc,
            value => Tz::from_str(value).map_or(Self::System, Self::Named),
        }
    }

    /// A timezone by its name. `None` for the system's own and for names
    /// nothing is known about: elsewhere they would mean another timezone.
    pub fn named(value: &str) -> Option<Self> {
        match Self::from_setting(value) {
            Self::System => None,
            timezone => Some(timezone),
        }
    }
}

/// Splits a UTC instant into the calendar fields of the display timezone.
pub fn to_display_parts(value: &DateTime<Utc>, timezone: DisplayTimezone) -> DateTimeParts {
    match timezone {
        DisplayTimezone::Utc => parts_from(value),
        DisplayTimezone::System => parts_from(&value.with_timezone(&Local)),
        DisplayTimezone::Named(timezone) => parts_from(&value.with_timezone(&timezone)),
    }
}

/// Converts picker calendar fields in the display timezone back to UTC.
pub fn from_display_parts(
    parts: DateTimeParts,
    timezone: DisplayTimezone,
) -> Option<DateTime<Utc>> {
    let month = u32::try_from(parts.month).ok()?;
    let day = u32::try_from(parts.day).ok()?;
    let hour = u32::try_from(parts.hour).ok()?;
    let minute = u32::try_from(parts.minute).ok()?;

    match timezone {
        DisplayTimezone::Utc => Utc
            .with_ymd_and_hms(parts.year, month, day, hour, minute, 0)
            .single(),
        DisplayTimezone::System => {
            resolve_local(Local.with_ymd_and_hms(parts.year, month, day, hour, minute, 0))
        }
        DisplayTimezone::Named(timezone) => {
            resolve_timezone(timezone.with_ymd_and_hms(parts.year, month, day, hour, minute, 0))
        }
    }
}

fn parts_from<Tz: TimeZone>(value: &DateTime<Tz>) -> DateTimeParts {
    DateTimeParts {
        year: value.year(),
        month: value.month() as i32,
        day: value.day() as i32,
        hour: value.hour() as i32,
        minute: value.minute() as i32,
    }
}

fn resolve_local(result: LocalResult<DateTime<Local>>) -> Option<DateTime<Utc>> {
    match result {
        LocalResult::Single(value) | LocalResult::Ambiguous(value, _) => {
            Some(value.with_timezone(&Utc))
        }
        LocalResult::None => None,
    }
}

fn resolve_timezone(result: LocalResult<DateTime<Tz>>) -> Option<DateTime<Utc>> {
    match result {
        LocalResult::Single(value) | LocalResult::Ambiguous(value, _) => {
            Some(value.with_timezone(&Utc))
        }
        LocalResult::None => None,
    }
}

/// The last instant of the day `days_ahead` days after `now`, in display time.
///
/// Due-date filters are expressed in calendar days ("due today", "due within a
/// week"), so the boundary has to be the end of a local day rather than a fixed
/// number of hours from now.
///
/// # Examples
///
/// ```
/// use chrono::{TimeZone, Utc};
/// use flequit_query::datetime::{end_of_day_after, DisplayTimezone};
///
/// let now = Utc.with_ymd_and_hms(2026, 1, 15, 9, 0, 0).unwrap();
/// assert_eq!(
///     end_of_day_after(&now, 0, DisplayTimezone::Utc),
///     Utc.with_ymd_and_hms(2026, 1, 15, 23, 59, 59).unwrap()
/// );
/// ```
pub fn end_of_day_after(
    now: &DateTime<Utc>,
    days_ahead: u64,
    timezone: DisplayTimezone,
) -> DateTime<Utc> {
    match timezone {
        DisplayTimezone::Utc => end_of_day_in(&Utc, now.with_timezone(&Utc), days_ahead),
        DisplayTimezone::System => end_of_day_in(&Local, now.with_timezone(&Local), days_ahead),
        DisplayTimezone::Named(timezone) => {
            end_of_day_in(&timezone, now.with_timezone(&timezone), days_ahead)
        }
    }
}

/// Resolves 23:59:59 of `now + days_ahead` in `tz` back to UTC.
///
/// A daylight-saving jump can make that wall-clock time ambiguous or
/// non-existent; both cases fall back to an instant on the intended day rather
/// than failing, since a filter boundary must always produce an answer.
fn end_of_day_in<Tz: TimeZone>(tz: &Tz, now: DateTime<Tz>, days_ahead: u64) -> DateTime<Utc> {
    let Some(day) = now.date_naive().checked_add_days(Days::new(days_ahead)) else {
        // Only reachable for a horizon of millions of days; treat it as "no bound".
        return DateTime::<Utc>::MAX_UTC;
    };
    let local = day
        .and_hms_opt(23, 59, 59)
        .expect("23:59:59 is a valid wall-clock time");

    match tz.from_local_datetime(&local) {
        LocalResult::Single(value) | LocalResult::Ambiguous(_, value) => value.with_timezone(&Utc),
        LocalResult::None => now
            .offset()
            .fix()
            .from_local_datetime(&local)
            .single()
            .expect("a fixed offset always resolves a local time")
            .with_timezone(&Utc),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_parts_round_trip_without_losing_minutes() {
        let value = Utc.with_ymd_and_hms(2026, 8, 9, 14, 35, 0).unwrap();
        let parts = to_display_parts(&value, DisplayTimezone::Utc);

        assert_eq!(
            parts,
            DateTimeParts {
                year: 2026,
                month: 8,
                day: 9,
                hour: 14,
                minute: 35,
            }
        );
        assert_eq!(from_display_parts(parts, DisplayTimezone::Utc), Some(value));
    }

    #[test]
    fn the_end_of_today_keeps_the_calendar_day() {
        let now = Utc.with_ymd_and_hms(2026, 3, 1, 0, 30, 0).unwrap();

        assert_eq!(
            end_of_day_after(&now, 0, DisplayTimezone::Utc),
            Utc.with_ymd_and_hms(2026, 3, 1, 23, 59, 59).unwrap()
        );
    }

    #[test]
    fn a_horizon_crosses_into_the_following_month() {
        let now = Utc.with_ymd_and_hms(2026, 1, 30, 12, 0, 0).unwrap();

        assert_eq!(
            end_of_day_after(&now, 3, DisplayTimezone::Utc),
            Utc.with_ymd_and_hms(2026, 2, 2, 23, 59, 59).unwrap()
        );
    }

    #[test]
    fn invalid_picker_fields_are_rejected() {
        let invalid = DateTimeParts {
            year: 2026,
            month: 2,
            day: 30,
            hour: 12,
            minute: 0,
        };

        assert_eq!(from_display_parts(invalid, DisplayTimezone::Utc), None);
    }
}
