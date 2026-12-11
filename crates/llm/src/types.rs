//! Types for talking to providers: the request, streaming events and the finished
//! response. The conversation itself (messages, blocks, tools) is defined in
//! `hame_proto::conversation`.

use std::collections::HashMap;

use bytes::Bytes;
use hame_proto::conversation::{Block, Message, StopReason, ToolDef, Usage};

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
    /// Asks the provider to compact the conversation instead of answering, with these
    /// instructions for the summary. Only for a provider whose `compacts` is true.
    pub compact: Option<String>,
}

/// How a compaction's summary is put to a model that can't take the provider's own block.
pub(crate) fn compaction_text(summary: &str) -> String {
    format!(
        "This session continues from an earlier part of the conversation, which was \
         summarized to save space. The summary:\n<summary>\n{summary}\n</summary>\n\nCarry on \
         from where it leaves off, without recapping it."
    )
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
