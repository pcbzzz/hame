//! Model provider interface and adapters.
//!
//! The agent loop talks to [`Provider`]: give it a canonical [`Request`], get back a stream
//! of [`Event`]s ending in a [`Completion`]. Each adapter translates to one API and keeps
//! that API's raw blocks so history can be replayed exactly. See
//! docs/architecture/models.md.

pub mod anthropic;
pub mod catalog;
pub mod provider;
pub mod providers;
pub mod types;

pub use provider::{ErrorKind, EventStream, LlmError, Provider};
pub use providers::Providers;
pub use types::{
    Attachment, Block, BlockKind, Completion, Event, Message, ProviderId, Raw, Request, Role,
    StopReason, ToolDef, Usage,
};
