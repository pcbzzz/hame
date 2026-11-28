//! The daemon's database: session event logs and the tables derived from them, plus
//! credential metadata, trusted projects and grants.
//!
//! - One SQLite database per daemon, in WAL mode.
//! - [`Store::write`] runs a closure in a transaction on the single writing connection, so
//!   each session's `seq` is gapless and events are broadcast in `seq` order after commit.
//! - [`Store::read`] runs a closure on a pooled read-only connection; reads never wait on
//!   writes.
//! - Each domain module adds its queries to [`Read`] and its changes to [`Write`].
//! - Subscriptions deliver stored history, then `CaughtUp`, then live events, with no gaps
//!   or duplicates.
//!
//! See docs/architecture/event-log.md.

mod credentials;
mod db;
mod error;
mod grants;
mod projects;
mod sessions;
mod store;

pub use db::SCHEMA_VERSION;
pub use error::StoreError;
pub use grants::Grant;
pub use sessions::Written;
pub use sessions::subscription::{Item, Subscription};
pub use store::{Read, Store, StoreOptions, Write};
