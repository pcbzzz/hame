//! The daemon's database: session event logs and the tables derived from them, plus
//! credential metadata, trusted projects and grants.
//!
//! - One SQLite database per daemon, in WAL mode.
//! - [`Store::write`] runs a closure in a transaction on the single writing connection, so
//!   each session's `seq` is gapless and events are broadcast in `seq` order after commit.
//! - [`Store::read`] runs a closure on a pooled read-only connection; reads never wait on
//!   writes.
//! - [`View`] reaches each domain's handle from a transaction: its queries from either,
//!   its changes only from a [`Write`].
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

pub use credentials::Credentials;
pub use db::SCHEMA_VERSION;
pub use error::StoreError;
pub use grants::{Grant, Grants};
pub use projects::Projects;
pub use sessions::inbox::Inbox;
pub use sessions::subscription::{Item, Subscription};
pub use sessions::{Sessions, Written};
pub use store::{Read, Store, StoreOptions, View, Write};
