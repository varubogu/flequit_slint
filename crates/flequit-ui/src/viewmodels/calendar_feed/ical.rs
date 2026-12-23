//! Writing events as an iCalendar file (RFC 5545).

use chrono::{DateTime, Utc};

use super::Event;

/// The longest line allowed, in octets, without its line break.
const MAX_LINE_OCTETS: usize = 75;

/// A complete calendar named `name`.
///
/// The same events always give the same bytes, so an unchanged calendar does
/// not have to be written again.
pub fn render(name: &str, events: &[Event]) -> String {
    let mut out = String::new();
    let name = escape(name);
    for text in [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//Flequit//Calendar export//EN",
        "CALSCALE:GREGORIAN",
        "METHOD:PUBLISH",
        // The standard name (RFC 7986), and the one most apps read.
        &format!("NAME:{name}"),
        &format!("X-WR-CALNAME:{name}"),
        "REFRESH-INTERVAL;VALUE=DURATION:PT1H",
        "X-PUBLISHED-TTL:PT1H",
    ] {
        line(&mut out, text);
    }
    for event in events {
        render_event(&mut out, event);
    }
    line(&mut out, "END:VCALENDAR");
    out
}

fn render_event(out: &mut String, event: &Event) {
    line(out, "BEGIN:VEVENT");
    line(out, &format!("UID:{}", event.uid));
    line(out, &format!("DTSTAMP:{}", utc_stamp(&event.updated_at)));
    line(out, &format!("DTSTART:{}", utc_stamp(&event.start)));
    // Without an end the event is the moment it starts at.
    if event.end > event.start {
        line(out, &format!("DTEND:{}", utc_stamp(&event.end)));
    }
    line(out, &format!("SUMMARY:{}", escape(&event.summary)));
    if event.cancelled {
        line(out, "STATUS:CANCELLED");
    }
    // A task does not make its owner look busy to other people.
    line(out, "TRANSP:TRANSPARENT");
    line(out, "END:VEVENT");
}

pub(super) fn utc_stamp(value: &DateTime<Utc>) -> String {
    value.format("%Y%m%dT%H%M%SZ").to_string()
}

/// Escapes a TEXT value. Control characters other than line breaks are not
/// allowed in one and are dropped.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.replace("\r\n", "\n").chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' | '\r' => out.push_str("\\n"),
            '\t' => out.push(' '),
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
    }
    out
}

/// Appends one content line, folded between characters where it is too long.
fn line(out: &mut String, text: &str) {
    let mut used = 0;
    for ch in text.chars() {
        if used + ch.len_utf8() > MAX_LINE_OCTETS {
            // The space that marks a continuation counts toward its length.
            out.push_str("\r\n ");
            used = 1;
        }
        out.push(ch);
        used += ch.len_utf8();
    }
    out.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use pretty_assertions::assert_eq;

    use super::*;

    fn at(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 2, hour, 30, 0).unwrap()
    }

    fn event(summary: &str) -> Event {
        Event {
            uid: "t1@flequit".into(),
            summary: summary.into(),
            start: at(9),
            end: at(10),
            updated_at: at(1),
            cancelled: false,
        }
    }

    #[test]
    fn a_calendar_lists_its_events_in_utc() {
        assert_eq!(
            render("Work", &[event("Review")]),
            [
                "BEGIN:VCALENDAR",
                "VERSION:2.0",
                "PRODID:-//Flequit//Calendar export//EN",
                "CALSCALE:GREGORIAN",
                "METHOD:PUBLISH",
                "NAME:Work",
                "X-WR-CALNAME:Work",
                "REFRESH-INTERVAL;VALUE=DURATION:PT1H",
                "X-PUBLISHED-TTL:PT1H",
                "BEGIN:VEVENT",
                "UID:t1@flequit",
                "DTSTAMP:20260302T013000Z",
                "DTSTART:20260302T093000Z",
                "DTEND:20260302T103000Z",
                "SUMMARY:Review",
                "TRANSP:TRANSPARENT",
                "END:VEVENT",
                "END:VCALENDAR",
                "",
            ]
            .join("\r\n")
        );
    }

    #[test]
    fn a_moment_has_no_end_and_a_cancelled_task_says_so() {
        let text = render(
            "Work",
            &[Event {
                end: at(9),
                cancelled: true,
                ..event("Review")
            }],
        );
        assert!(!text.contains("DTEND"));
        assert!(text.contains("STATUS:CANCELLED\r\n"));
    }

    #[test]
    fn text_cannot_break_out_of_its_line() {
        let text = render("a;b", &[event("x, y\\z\r\nEND:VEVENT\u{7}")]);
        assert!(text.contains("NAME:a\\;b\r\n"));
        assert!(text.contains("SUMMARY:x\\, y\\\\z\\nEND:VEVENT\r\n"));
    }

    #[test]
    fn long_lines_are_folded_between_characters() {
        let title = "会議の準備".repeat(20);
        let text = render("Work", &[event(&title)]);
        assert!(text.split("\r\n").all(|line| line.len() <= 75));
        assert!(text.replace("\r\n ", "").contains(&title));
    }
}
