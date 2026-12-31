//! Laying tasks out on the calendar and the Gantt chart.
//!
//! Pure: everything here works on local calendar values (the display
//! timezone's wall clock) and knows nothing about Slint. The ViewModel in
//! `viewmodels/app/schedule.rs` turns the results into models.
//!
//! Positions cross the boundary as minutes from the shown period's first
//! midnight ("offsets"), so the view only multiplies them by a length and the
//! calendar arithmetic stays here
//! (`docs/ja/develop/design/ui/page/main/schedule.md`).

pub mod layout;
pub mod period;
pub mod span;

pub use layout::{CalendarSegment, month_cells, week_segments};
pub use period::{Period, Scale, WeekStart};
pub use span::{Edge, Moved, Span, future_spans, offset_of, reschedule, snap, task_span, time_at};
