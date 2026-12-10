//! The daemon's database: session event logs and the tables derived from them, plus
//! providers, trusted projects, grants and the device list.
//!
//! - One SQLite database per daemon, in WAL mode.
//! - [`Store::write`] runs a closure in a transaction on the single writing connection, so
//!   each session's `seq` is gapless and events are broadcast in `seq` order after commit.
//! - [`Store::read`] runs a closure on a pooled read-only connection; reads never wait on
//!   writes.
//! - A [`Tx`] reaches each domain's handle: `tx.sessions()`, `tx.providers()`, ….
//! - Subscriptions deliver the newest page of stored events, then `CaughtUp`, then live
//!   events, with no duplicates and every skipped range announced; older pages come from
//!   [`Store::history`].
//!
//! See docs/architecture/event-log.md.

mod blobs;
mod commands;
mod db;
mod devices;
mod error;
mod grants;
mod models;
mod projects;
mod providers;
mod sessions;
mod store;

pub use blobs::Blobs;
pub use commands::{Command, Commands};
pub use db::SCHEMA_VERSION;
pub use devices::{DeviceOps, NodeAddresses, NodeSnapshots};
pub use error::StoreError;
pub use grants::{Grant, Grants};
pub use models::Models;
pub use projects::Projects;
pub use providers::Providers;
pub use sessions::inbox::Inbox;
pub use sessions::subscription::{Item, Subscription};
pub use sessions::tasks::TaskLists;
pub use sessions::{Sessions, Written};
pub use store::{Store, StoreOptions, Tx};
