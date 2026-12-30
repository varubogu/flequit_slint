//! Local notifications, used by the reminder feature.
//!
//! Mobile platforms require an explicit permission grant before the first
//! notification, and may schedule notifications through the OS rather than the
//! process — do not assume the app is running when one fires.

use std::collections::HashSet;

use chrono::{DateTime, Utc};

/// A notification to display to the user.
#[derive(Debug, Clone)]
pub struct NotificationRequest {
    pub title: String,
    pub body: String,
    /// Domain identifier (e.g. a task id) echoed back when the user taps the
    /// notification, so the app can navigate to the right place.
    pub payload: Option<String>,
}

/// A notification to display at a future time.
#[derive(Debug, Clone)]
pub struct ScheduledNotification {
    pub request: NotificationRequest,
    pub scheduled_at: DateTime<Utc>,
}

/// Handle to a delivered or scheduled notification.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NotificationId(pub String);

impl NotificationId {
    pub fn scheduled(payload: &str, scheduled_at: &DateTime<Utc>) -> Self {
        Self(format!("{payload}@{}", scheduled_at.to_rfc3339()))
    }
}

/// The entries of `pending` that are not in `kept`.
///
/// `pending` is what the iOS bridge returns: one identifier per line.
#[allow(dead_code)] // Only the iOS backend calls it.
pub(crate) fn stale_ids(pending: &str, kept: &[NotificationId]) -> Vec<NotificationId> {
    let kept: HashSet<&str> = kept.iter().map(|id| id.0.as_str()).collect();
    pending
        .lines()
        .filter(|id| !id.is_empty() && !kept.contains(id))
        .map(|id| NotificationId(id.to_string()))
        .collect()
}

/// Result of asking the OS for notification permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionState {
    Granted,
    Denied,
    /// The user has not been asked yet.
    NotDetermined,
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::{NotificationId, stale_ids};

    #[test]
    fn scheduled_notification_id_is_stable_and_timestamp_specific() {
        let first = Utc.with_ymd_and_hms(2026, 9, 7, 12, 0, 0).unwrap();
        let second = Utc.with_ymd_and_hms(2026, 9, 7, 12, 5, 0).unwrap();

        assert_eq!(
            NotificationId::scheduled("task-1", &first),
            NotificationId::scheduled("task-1", &first)
        );
        assert_ne!(
            NotificationId::scheduled("task-1", &first),
            NotificationId::scheduled("task-1", &second)
        );
    }

    #[test]
    fn only_pending_notifications_missing_from_the_list_are_stale() {
        let at = Utc.with_ymd_and_hms(2026, 9, 7, 12, 0, 0).unwrap();
        let moved_to = Utc.with_ymd_and_hms(2026, 9, 7, 12, 5, 0).unwrap();
        let unchanged = NotificationId::scheduled("unchanged", &at);
        let deleted = NotificationId::scheduled("deleted", &at);
        let before_move = NotificationId::scheduled("moved", &at);
        let after_move = NotificationId::scheduled("moved", &moved_to);
        let pending = format!("{}\n{}\n{}", unchanged.0, deleted.0, before_move.0);

        assert_eq!(
            stale_ids(&pending, &[unchanged, after_move]),
            [deleted.clone(), before_move.clone()]
        );
        assert_eq!(stale_ids(&pending, &[]).len(), 3);
        assert!(stale_ids("", &[deleted]).is_empty());
    }
}
