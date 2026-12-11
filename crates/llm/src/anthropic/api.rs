//! The Messages API's own types: the request body, stream events and error bodies.
//!
//! Content blocks the API produced stay raw JSON: they're replayed exactly as received,
//! including types this crate doesn't model.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A streaming Messages request. Fields serialize in declaration order, so the same
/// request always gives the same bytes and the prompt cache's prefix stays stable.
#[derive(Debug, Serialize)]
pub struct MessagesRequest<'a> {
    pub model: &'a str,
    pub max_tokens: u32,
    pub stream: bool,
    /// Automatic prompt caching of the stable prefix.
    pub cache_control: CacheControl,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool<'a>>,
    pub thinking: Thinking,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<OutputConfig>,
    /// Asks for a compaction block instead of a reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<Compaction<'a>>,
    pub messages: Vec<MessageParam>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Compaction<'a> {
    /// Summarizes every message; `instructions` replace the default prompt.
    Summarize { instructions: &'a str },
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CacheControl {
    Ephemeral,
}

#[derive(Debug, Serialize)]
pub struct Tool<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub input_schema: &'a Value,
    /// Streams large inputs (file contents, code) as they're generated instead of in one
    /// burst at the end.
    pub eager_input_streaming: bool,
    /// Keeps the tool out of the cached prefix until a tool reference loads it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub defer_loading: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Thinking {
    Adaptive { display: ThinkingDisplay },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingDisplay {
    /// Readable summaries, so clients can show reasoning.
    Summarized,
}

#[derive(Debug, Serialize)]
pub struct OutputConfig {
    pub effort: String,
}

#[derive(Debug, Serialize)]
pub struct MessageParam {
    pub role: Role,
    pub content: Vec<ContentParam>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    System,
}

/// A content block in a request: one built from canonical content, or one the API produced
/// earlier, sent back exactly as received.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ContentParam {
    Block(BlockParam),
    Replayed(Value),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlockParam {
    Text {
        text: String,
    },
    Image {
        source: Base64Source,
    },
    Document {
        source: Base64Source,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: Vec<ContentParam>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
    ToolReference {
        tool_name: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename = "base64")]
pub struct Base64Source {
    pub media_type: String,
    pub data: String,
}

/// One server-sent event's data.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    MessageStart {
        message: MessageStart,
    },
    ContentBlockStart {
        index: usize,
        content_block: Map<String, Value>,
    },
    ContentBlockDelta {
        index: usize,
        delta: Delta,
    },
    ContentBlockStop {
        index: usize,
    },
    MessageDelta {
        delta: MessageDelta,
        usage: Option<UsageBody>,
    },
    MessageStop,
    Ping,
    Error {
        error: ErrorBody,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct MessageStart {
    pub id: Option<String>,
    pub model: Option<String>,
    pub usage: Option<UsageBody>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delta {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        thinking: String,
    },
    SignatureDelta {
        signature: String,
    },
    InputJsonDelta {
        partial_json: String,
    },
    CitationsDelta {
        citation: Value,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct MessageDelta {
    pub stop_reason: Option<String>,
    pub stop_details: Option<StopDetails>,
}

#[derive(Debug, Deserialize)]
pub struct StopDetails {
    pub category: Option<String>,
}

/// Token counts. Each event carries some of them; later values replace earlier ones.
#[derive(Debug, Deserialize)]
pub struct UsageBody {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    /// Each step's own counts when a compaction ran.
    pub iterations: Option<Vec<UsageBody>>,
}

/// One page of `GET /v1/models`.
#[derive(Debug, Deserialize)]
pub struct ModelsPage {
    pub data: Vec<Model>,
    pub has_more: bool,
    pub last_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Model {
    pub id: String,
    pub display_name: String,
    pub max_input_tokens: Option<u32>,
    pub max_tokens: Option<u32>,
    pub capabilities: Option<Capabilities>,
}

#[derive(Debug, Deserialize)]
pub struct Capabilities {
    /// `{"supported": true, "low": {"supported": true}, …}`, levels lowest first.
    pub effort: Option<Map<String, Value>>,
}

/// The body of a failed response.
#[derive(Debug, Deserialize)]
pub struct ErrorResponse {
    pub error: ErrorBody,
}

#[derive(Debug, Deserialize)]
pub struct ErrorBody {
    #[serde(rename = "type")]
    pub error_type: String,
    pub message: String,
    /// Set on some errors, e.g. `enforced_spend_limit_reached`.
    pub error_code: Option<String>,
}
