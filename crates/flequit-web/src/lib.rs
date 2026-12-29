//! Flequit in the browser.
//!
//! The same UI and domain layer as the app (`flequit-ui`, `flequit-core`) on top
//! of storage that lives in memory and on the sync server
//! (`flequit-infrastructure-web`). Nothing is kept in the browser, settings
//! included.
//!
//! | Module | Responsibility |
//! |---|---|
//! | [`page`] | Wires the UI to the storage. Builds and runs on the host as well |
//! | `browser` | What `web/start.js` calls (feature `wasm`) |
//!
//! `browser` is gated on a feature, not on `target_arch`: `cfg(target_arch = ...)`
//! is reserved for `flequit-platform`.
//!
//! Design: `docs/ja/develop/design/data/web-app.md`. Running it: `web/README.md`

#[cfg(feature = "wasm")]
mod browser;
pub mod page;

pub use page::Page;
