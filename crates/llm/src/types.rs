//! Types for talking to providers: the request, streaming events and the finished
//! response. The conversation itself (messages, blocks, tools) is defined in
//! `hame_proto::conversation` and re-exported here.

use std::collections::HashMap;

use bytes::Bytes;
pub use hame_proto::conversation::{
    Attachment, Block, Message, ProviderId, Raw, Role, StopReason, ToolDef, Usage,
};

/// One model request.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDef>,
    /// One of the model's own reasoning levels; `None` uses the model's default.
    pub reasoning: Option<String>,
    pub max_tokens: u32,
    /// The bytes of every attachment the messages refer to, by hash.
    pub attachments: HashMap<String, Bytes>,
}

/// The kind of a block that has started streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockKind {
    Text,
    Reasoning,
    ToolUse { id: String, name: String },
    Other(String),
}

/// The finished response: the assistant message, why it stopped, and token usage.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub message: Message,
    pub stop: StopReason,
    pub usage: Usage,
}

/// What a provider stream yields, in order. Deltas are for live display; `BlockStop`
/// carries the complete block, and `Done` the whole response.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    MessageStart { id: Option<String>, model: String },
    BlockStart { index: usize, kind: BlockKind },
    TextDelta { index: usize, text: String },
    ReasoningDelta { index: usize, text: String },
    ToolInputDelta { index: usize, partial_json: String },
    BlockStop { index: usize, block: Block },
    Usage(Usage),
    Done(Completion),
}
