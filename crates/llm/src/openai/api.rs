//! The Responses API's own types: the request body, stream events, errors and the model
//! list. Output items stay raw JSON: they're replayed exactly as received.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A streaming, stateless Responses request: nothing is kept on OpenAI's side, so the whole
/// history is sent each time. Fields serialize in declaration order, so the same request
/// always gives the same bytes and the prompt cache's prefix stays stable.
#[derive(Debug, Serialize)]
pub struct ResponsesRequest<'a> {
    pub model: &'a str,
    pub stream: bool,
    pub store: bool,
    /// The system prompt leads `input` as a developer message rather than going in
    /// `instructions`, which GPT-6.2 models never cache.
    pub input: Vec<InputItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<FunctionTool<'a>>,
    pub reasoning: Reasoning,
    pub max_output_tokens: u32,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename = "function")]
pub struct FunctionTool<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub parameters: &'a Value,
    /// Strict mode requires schemas our tools don't follow (every property required).
    pub strict: bool,
}

#[derive(Debug, Serialize)]
pub struct Reasoning {
    /// Left out when none is chosen, so the model's own default applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub summary: ReasoningSummary,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSummary {
    /// Readable summaries, so clients can show reasoning.
    Auto,
}

/// An input item: one built from canonical content, or an output item OpenAI produced
/// earlier, sent back exactly as received.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum InputItem {
    Item(ItemParam),
    Replayed(Value),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ItemParam {
    Message {
        role: Role,
        content: MessageContent,
    },
    FunctionCall {
        call_id: String,
        name: String,
        arguments: String,
    },
    FunctionCallOutput {
        call_id: String,
        output: Vec<ContentPart>,
    },
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    /// Instructions mid-conversation.
    Developer,
}

/// A message's content: parts for input, plain text for an assistant's earlier reply.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum MessageContent {
    Parts(Vec<ContentPart>),
    Text(String),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    InputText { text: String },
    InputImage { image_url: String, detail: Detail },
    InputFile { filename: String, file_data: String },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Detail {
    Auto,
}

/// One server-sent event's data.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum StreamEvent {
    #[serde(rename = "response.created")]
    Created { response: Response },
    #[serde(rename = "response.output_item.added")]
    OutputItemAdded {
        output_index: usize,
        item: Map<String, Value>,
    },
    #[serde(rename = "response.output_item.done")]
    OutputItemDone {
        output_index: usize,
        item: Map<String, Value>,
    },
    #[serde(rename = "response.output_text.delta")]
    OutputTextDelta { output_index: usize, delta: String },
    #[serde(rename = "response.refusal.delta")]
    RefusalDelta { output_index: usize, delta: String },
    #[serde(rename = "response.function_call_arguments.delta")]
    FunctionCallArgumentsDelta { output_index: usize, delta: String },
    #[serde(rename = "response.reasoning_summary_part.added")]
    ReasoningSummaryPartAdded {
        output_index: usize,
        summary_index: usize,
    },
    #[serde(rename = "response.reasoning_summary_text.delta")]
    ReasoningSummaryTextDelta { output_index: usize, delta: String },
    #[serde(rename = "response.completed")]
    Completed { response: Response },
    #[serde(rename = "response.incomplete")]
    Incomplete { response: Response },
    #[serde(rename = "response.failed")]
    Failed { response: Response },
    #[serde(rename = "error")]
    Error {
        code: Option<String>,
        message: String,
    },
    #[serde(other)]
    Other,
}

/// The response object carried by lifecycle events.
#[derive(Debug, Deserialize)]
pub struct Response {
    pub id: Option<String>,
    pub model: Option<String>,
    pub incomplete_details: Option<IncompleteDetails>,
    pub error: Option<ErrorObject>,
    pub usage: Option<UsageBody>,
}

#[derive(Debug, Deserialize)]
pub struct IncompleteDetails {
    /// `max_output_tokens`, `content_filter`, …
    pub reason: Option<String>,
}

/// Token counts. `input_tokens` includes the cached ones.
#[derive(Debug, Deserialize)]
pub struct UsageBody {
    pub input_tokens: u64,
    #[serde(default)]
    pub input_tokens_details: InputTokensDetails,
    pub output_tokens: u64,
}

#[derive(Debug, Default, Deserialize)]
pub struct InputTokensDetails {
    #[serde(default)]
    pub cached_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

/// An error, in a failed response's body, a failed response object, or an `error` event.
#[derive(Debug, Deserialize)]
pub struct ErrorObject {
    pub message: String,
    pub code: Option<String>,
    #[serde(rename = "type")]
    pub error_type: Option<String>,
}

/// The body of a failed HTTP response.
#[derive(Debug, Deserialize)]
pub struct ErrorResponse {
    pub error: ErrorObject,
}

/// `GET /v1/models`: ids only, no limits.
#[derive(Debug, Deserialize)]
pub struct ModelList {
    pub data: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
pub struct ModelEntry {
    pub id: String,
}
