//! 同期サーバによる予定表の配信（`docs/ja/develop/design/data/calendar-delivery.md`）

pub use crate::ports::server_calendar::{
    MAX_SERVER_CALENDARS, ServerCalendar, ServerCalendarProblem, ServerCalendarSettings,
};
pub use crate::services::server_calendar_service::{calendars, create, delete, rotate, use_query};
