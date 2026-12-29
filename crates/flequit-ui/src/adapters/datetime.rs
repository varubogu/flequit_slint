//! Date and time formatting for display.
//!
//! Domain values are always UTC (`docs/ja/develop/design/data/data-model.md`).
//! Conversion to the user's timezone happens here and in
//! [`flequit_query::datetime`] and nowhere else, and the timezone is always an explicit argument rather than an ambient default.

use std::fmt::Write;

use chrono::format::StrftimeItems;
use chrono::{DateTime, Local, Utc};

pub use flequit_query::datetime::{
    DateTimeParts, DisplayTimezone, end_of_day_after, from_display_parts, to_display_parts,
};

pub const DEFAULT_DATETIME_FORMAT: &str = "%Y-%m-%d %H:%M";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateTimeDisplaySettings {
    pub timezone: DisplayTimezone,
    pub format: String,
}

impl DateTimeDisplaySettings {
    pub fn new(timezone: &str, format: &str) -> Self {
        Self {
            timezone: DisplayTimezone::from_setting(timezone),
            format: format.to_string(),
        }
    }

    pub fn effective_format(&self) -> &str {
        if self.format.is_empty() {
            DEFAULT_DATETIME_FORMAT
        } else {
            &self.format
        }
    }
}

/// Formats an instant for display in the task list and detail pane.
///
/// # Examples
///
/// ```
/// use chrono::{TimeZone, Utc};
/// use flequit_ui::adapters::datetime::{format_due, DateTimeDisplaySettings};
///
/// let due = Utc.with_ymd_and_hms(2026, 1, 15, 23, 59, 0).unwrap();
/// let display = DateTimeDisplaySettings::new("UTC", "");
/// assert_eq!(format_due(&due, &display), "2026-01-15 23:59");
/// ```
pub fn format_due(value: &DateTime<Utc>, settings: &DateTimeDisplaySettings) -> String {
    try_format(value, settings).unwrap_or_else(|| {
        let fallback = DateTimeDisplaySettings {
            timezone: settings.timezone,
            format: DEFAULT_DATETIME_FORMAT.to_string(),
        };
        try_format(value, &fallback).expect("the built-in datetime format is valid")
    })
}

pub fn try_format(value: &DateTime<Utc>, settings: &DateTimeDisplaySettings) -> Option<String> {
    let items = StrftimeItems::new(settings.effective_format());
    let mut output = String::new();
    let result = match settings.timezone {
        DisplayTimezone::Utc => write!(&mut output, "{}", value.format_with_items(items)),
        DisplayTimezone::System => write!(
            &mut output,
            "{}",
            value.with_timezone(&Local).format_with_items(items)
        ),
        DisplayTimezone::Named(timezone) => write!(
            &mut output,
            "{}",
            value.with_timezone(&timezone).format_with_items(items)
        ),
    };
    result.ok().map(|()| output)
}

/// Whether a due date has passed relative to `now`.
///
/// Completed tasks are never overdue; the caller passes `completed` so this
/// stays a single decision point.
///
/// # Examples
///
/// ```
/// use chrono::{TimeZone, Utc};
/// use flequit_ui::adapters::datetime::is_overdue;
///
/// let now = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
/// let due = Utc.with_ymd_and_hms(2026, 1, 15, 0, 0, 0).unwrap();
/// assert!(is_overdue(Some(&due), false, &now));
/// assert!(!is_overdue(Some(&due), true, &now));
/// assert!(!is_overdue(None, false, &now));
/// ```
pub fn is_overdue(due: Option<&DateTime<Utc>>, completed: bool, now: &DateTime<Utc>) -> bool {
    match due {
        Some(due) if !completed => due < now,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn utc_formatting_is_stable() {
        let value = Utc.with_ymd_and_hms(2026, 12, 31, 9, 5, 0).unwrap();
        let display = DateTimeDisplaySettings::new("UTC", "");
        assert_eq!(format_due(&value, &display), "2026-12-31 09:05");
    }

    #[test]
    fn named_timezone_and_custom_format_are_applied() {
        let value = Utc.with_ymd_and_hms(2026, 1, 15, 23, 59, 0).unwrap();
        let display = DateTimeDisplaySettings::new("Asia/Tokyo", "%Y/%m/%d %H:%M");

        assert_eq!(format_due(&value, &display), "2026/01/16 08:59");
        assert_eq!(
            to_display_parts(&value, display.timezone),
            DateTimeParts {
                year: 2026,
                month: 1,
                day: 16,
                hour: 8,
                minute: 59,
            }
        );
    }

    #[test]
    fn invalid_custom_format_falls_back_for_due_labels() {
        let value = Utc.with_ymd_and_hms(2026, 1, 15, 23, 59, 0).unwrap();
        let display = DateTimeDisplaySettings::new("UTC", "%Q");

        assert!(try_format(&value, &display).is_none());
        assert_eq!(format_due(&value, &display), "2026-01-15 23:59");
    }

    #[test]
    fn a_due_date_in_the_future_is_not_overdue() {
        let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let due = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
        assert!(!is_overdue(Some(&due), false, &now));
    }
}
