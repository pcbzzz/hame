//! The conversation model shared by sessions and provider adapters: messages made of
//! blocks, tools, stop reasons and usage. Session events store these; the `llm` crate
//! translates them to and from each provider's API.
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

impl ProviderId {
    pub const ALL: &[ProviderId] = &[ProviderId::Anthropic];

    /// The id as written in config and credentials (`anthropic`).
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderId::Anthropic => "anthropic",
        }
    }

    /// The name shown to people (`Anthropic`).
    pub fn name(self) -> &'static str {
        match self {
            ProviderId::Anthropic => "Anthropic",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.as_str() == id)
    }
}

/// A provider's own JSON for a block, with where it came from. Some providers only accept
/// a block back from the same model or account (e.g. Anthropic thinking blocks), so all
/// three are recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
        raw: Option<Raw>,
    },
    Image {
        attachment: Attachment,
    },
    /// A document such as a PDF, given to the model whole.
    Document {
        attachment: Attachment,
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
    /// Inside a tool result: loads a deferred tool, whose definition the provider expands
    /// in place (see docs/architecture/tools.md).
    ToolReference {
        name: String,
    },
    /// A block type this crate doesn't model, kept so it can be replayed.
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

    /// The attachments this block refers to, including inside tool results.
    pub fn attachments(&self) -> Vec<&Attachment> {
        match self {
            Block::Image { attachment } | Block::Document { attachment } => vec![attachment],
            Block::ToolResult { content, .. } => {
                content.iter().flat_map(Block::attachments).collect()
            }
            Block::Text { .. }
            | Block::ToolUse { .. }
            | Block::Reasoning { .. }
            | Block::ToolReference { .. }
            | Block::Other { .. } => Vec::new(),
        }
    }

    pub fn raw(&self) -> Option<&Raw> {
        match self {
            Block::Text { raw, .. } | Block::ToolUse { raw, .. } => raw.as_ref(),
            Block::Reasoning { raw, .. } | Block::Other { raw } => Some(raw),
            Block::Image { .. }
            | Block::Document { .. }
            | Block::ToolResult { .. }
            | Block::ToolReference { .. } => None,
        }
    }
}

/// Content stored outside the event log, named by the BLAKE3 hash of its bytes. Clients
/// fetch it when they show it; requests to a model carry its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Lowercase hex BLAKE3 hash of the content.
    pub hash: String,
    pub media_type: String,
    /// Size in bytes.
    pub size: u64,
    /// Width and height in pixels, for images.
    pub dimensions: Option<(u32, u32)>,
}

/// A tool the model may call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema for the tool's input.
    pub input_schema: Value,
    /// Deferred tools aren't loaded into the model's context until a tool search loads
    /// them (see docs/architecture/tools.md).
    #[serde(default)]
    pub deferred: bool,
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
