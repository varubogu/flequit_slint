//! Flequit の同期サーバ
//!
//! 今は保存（[`store`]）だけがある。HTTP の口とログインは次の段階で足す。
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`

pub mod store;
