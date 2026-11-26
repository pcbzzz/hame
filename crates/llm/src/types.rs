//! The canonical conversation model every provider adapter translates to and from.
//!
//! Blocks that came from a provider keep their raw JSON exactly as assembled, tagged with
//! where it came from, so later requests can send it back unchanged (see
//! docs/architecture/models.md).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Which API produced a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    Anthropic,
}

/// A provider's own JSON for a block, with where it came from. Some providers only accept
/// a block back from the same model or account (e.g. Anthropic thinking blocks), so all
/// three are recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Raw {
    pub provider: ProviderId,
    pub model: String,
    /// The credential the block was produced with.
    pub credential: String,
    pub json: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    /// An instruction added mid-conversation, appended rather than edited into the system
    /// prompt so history stays append-only.
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Block>,
}

impl Message {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![Block::text(text)],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
        raw: Option<Raw>,
    },
    Image {
        media_type: String,
        /// Base64-encoded image data.
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
        /// False when the input was cut off (max tokens, refusal) or isn't valid JSON. An
        /// incomplete tool call must never be run.
        complete: bool,
        raw: Option<Raw>,
    },
    ToolResult {
        tool_use_id: String,
        content: Vec<Block>,
        is_error: bool,
    },
    /// Model reasoning. Opaque: only `summary` is meant for people; `raw` is replayed.
    Reasoning {
        summary: Option<String>,
        raw: Raw,
    },
    /// A block type this crate doesn't model yet, kept so it can be replayed.
    Other {
        raw: Raw,
    },
}

impl Block {
    pub fn text(text: impl Into<String>) -> Self {
        Block::Text {
            text: text.into(),
            raw: None,
        }
    }

    pub fn raw(&self) -> Option<&Raw> {
        match self {
            Block::Text { raw, .. } | Block::ToolUse { raw, .. } => raw.as_ref(),
            Block::Reasoning { raw, .. } | Block::Other { raw } => Some(raw),
            Block::Image { .. } | Block::ToolResult { .. } => None,
        }
    }
}

/// A tool the model may call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema for the tool's input.
    pub input_schema: Value,
}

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
}

/// The kind of a block that has started streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockKind {
    Text,
    Reasoning,
    ToolUse { id: String, name: String },
    Other(String),
}

/// Why the model stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    StopSequence,
    /// A provider safety system declined. `category` is the provider's reason, if given.
    Refusal {
        category: Option<String>,
    },
    /// A provider-side tool needs another round trip; send the conversation again.
    PauseTurn,
    Other {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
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
