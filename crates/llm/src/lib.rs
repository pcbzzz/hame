//! Model provider interface and adapters.
//!
//! The agent loop talks to [`Provider`]: give it a canonical [`Request`], get back a stream
//! of [`Event`]s ending in a [`Completion`]. Each adapter translates to one API and keeps
//! that API's raw blocks so history can be replayed exactly. See
//! docs/architecture/models.md.

pub mod anthropic;
pub mod catalog;
pub mod connector;
pub mod provider;
pub mod types;

pub use connector::Connector;
pub use provider::{ErrorKind, EventStream, LlmError, Provider};
pub use types::{
    ApiFormat, Attachment, Block, BlockKind, Completion, Event, Message, Raw, Request, Role,
    StopReason, ToolDef, Usage,
};
