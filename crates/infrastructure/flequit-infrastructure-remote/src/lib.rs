//! 同期サーバの HTTP クライアント
//!
//! ここにあるのは通信だけで、受け取ったものを信じてよいかは呼び出す側が署名で確かめる。
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`、`docs/ja/develop/design/data/authentication.md`

mod client;
mod error;
mod events;
mod login;

pub use client::{Client, ServerUrl};
pub use error::RemoteError;
pub use events::Events;
pub use login::LoginAttempt;
