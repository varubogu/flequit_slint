//! What a query finds, when a repeating task comes round again, and the
//! calendar made of both.
//!
//! Pure computations on domain values, without Slint, Tokio or a database: the
//! app and the sync server have to give the same answers
//! (`docs/ja/develop/design/data/calendar-delivery.md`).

pub mod calendar;
pub mod datetime;
pub mod occurrence;
pub mod search;
pub mod span;
pub mod tasks;
pub mod tree;
