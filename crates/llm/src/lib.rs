//! Model provider interface and adapters.
//!
//! The agent loop talks to [`Provider`]: give it a canonical [`Request`], get back a stream
//! of [`Event`]s ending in a [`Completion`]. Each adapter translates to one API and keeps
//! that API's raw blocks so history can be replayed exactly. See
//! docs/architecture/models.md.

pub mod anthropic;
pub mod catalog;

mod connector;
mod provider;
mod types;

pub use connector::Connector;
pub use provider::{ErrorKind, EventStream, LlmError, Provider};
pub use types::{BlockKind, Completion, Event, Request};
