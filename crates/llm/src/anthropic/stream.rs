//! Turning Messages API stream events into canonical [`Event`]s and a complete message.
//!
//! Each content block is assembled from its start event and deltas into the exact JSON
//! Anthropic expects back: text with its accumulated text and citations, thinking with its
//! thinking and signature, tool calls with their parsed input. Block types this crate doesn't model are
//! kept as they started.

use serde_json::{Map, Value};

use crate::anthropic::error;
use crate::provider::{ErrorKind, LlmError};
use crate::sse::SseEvent;
use crate::types::{
    Block, BlockKind, Completion, Event, Message, ProviderId, Raw, Role, StopReason, Usage,
};

#[derive(Debug)]
enum Partial {
    Text {
        start: Map<String, Value>,
        text: String,
        citations: Vec<Value>,
    },
    Thinking {
        start: Map<String, Value>,
        thinking: String,
        signature: String,
    },
    ToolUse {
        start: Map<String, Value>,
        id: String,
        name: String,
        input: String,
    },
    /// A block type this crate doesn't model. Input fragments (e.g. a server-side tool
    /// call's input) are still assembled so the block replays exactly.
    Other {
        start: Map<String, Value>,
        input: String,
    },
}

#[derive(Debug)]
pub(crate) struct Assembler {
    model: String,
    credential: String,
    partials: Vec<Option<Partial>>,
    blocks: Vec<Option<Block>>,
    usage: Usage,
    stop: Option<StopReason>,
    done: bool,
}

impl Assembler {
    pub(crate) fn new(model: impl Into<String>, credential: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            credential: credential.into(),
            partials: Vec::new(),
            blocks: Vec::new(),
            usage: Usage::default(),
            stop: None,
            done: false,
        }
    }

    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    /// Handles one SSE event, returning the canonical events it produces.
    pub(crate) fn handle(&mut self, sse: &SseEvent) -> Result<Vec<Event>, LlmError> {
        let data: Value = serde_json::from_str(&sse.data)
            .map_err(|e| protocol(format!("invalid JSON in `{}` event: {e}", sse.event)))?;
        let kind = data
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or(&sse.event);
        match kind {
            "message_start" => self.message_start(&data),
            "content_block_start" => self.block_start(&data),
            "content_block_delta" => self.block_delta(&data),
            "content_block_stop" => self.block_stop(&data),
            "message_delta" => self.message_delta(&data),
            "message_stop" => self.message_stop(),
            "ping" => Ok(Vec::new()),
            "error" => Err(error::from_stream_event(&data)),
            other => {
                tracing::debug!(event = other, "ignoring unknown stream event");
                Ok(Vec::new())
            }
        }
    }

    fn message_start(&mut self, data: &Value) -> Result<Vec<Event>, LlmError> {
        let message = data
            .get("message")
            .ok_or_else(|| protocol("message_start without message"))?;
        if let Some(model) = message.get("model").and_then(Value::as_str) {
            self.model = model.to_string();
        }
        if let Some(usage) = message.get("usage") {
            merge_usage(&mut self.usage, usage);
        }
        Ok(vec![Event::MessageStart {
            id: message
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string),
            model: self.model.clone(),
        }])
    }

    fn block_start(&mut self, data: &Value) -> Result<Vec<Event>, LlmError> {
        let index = index(data)?;
        let start = data
            .get("content_block")
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| protocol("content_block_start without content_block"))?;
        let block_type = start
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let (partial, kind) = match block_type.as_str() {
            "text" => (
                Partial::Text {
                    text: str_field(&start, "text"),
                    citations: Vec::new(),
                    start,
                },
                BlockKind::Text,
            ),
            "thinking" => (
                Partial::Thinking {
                    thinking: str_field(&start, "thinking"),
                    signature: str_field(&start, "signature"),
                    start,
                },
                BlockKind::Reasoning,
            ),
            "redacted_thinking" => (
                Partial::Other {
                    start,
                    input: String::new(),
                },
                BlockKind::Reasoning,
            ),
            "tool_use" => {
                let id = str_field(&start, "id");
                let name = str_field(&start, "name");
                (
                    Partial::ToolUse {
                        id: id.clone(),
                        name: name.clone(),
                        input: String::new(),
                        start,
                    },
                    BlockKind::ToolUse { id, name },
                )
            }
            other => (
                Partial::Other {
                    start,
                    input: String::new(),
                },
                BlockKind::Other(other.to_string()),
            ),
        };
        if self.partials.len() <= index {
            self.partials.resize_with(index + 1, || None);
        }
        self.partials[index] = Some(partial);
        Ok(vec![Event::BlockStart { index, kind }])
    }

    fn block_delta(&mut self, data: &Value) -> Result<Vec<Event>, LlmError> {
        let index = index(data)?;
        let delta = data
            .get("delta")
            .ok_or_else(|| protocol("content_block_delta without delta"))?;
        let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
        let text = |field: &str| {
            delta
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let partial = self
            .partials
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or_else(|| protocol(format!("delta for block {index}, which hasn't started")))?;
        let event = match (partial, delta_type) {
            (Partial::Text { text: buf, .. }, "text_delta") => {
                let t = text("text");
                buf.push_str(&t);
                Some(Event::TextDelta { index, text: t })
            }
            (Partial::Text { citations, .. }, "citations_delta") => {
                if let Some(citation) = delta.get("citation") {
                    citations.push(citation.clone());
                }
                None
            }
            (Partial::Thinking { thinking, .. }, "thinking_delta") => {
                let t = text("thinking");
                thinking.push_str(&t);
                Some(Event::ReasoningDelta { index, text: t })
            }
            (Partial::Thinking { signature, .. }, "signature_delta") => {
                signature.push_str(&text("signature"));
                None
            }
            (Partial::ToolUse { input, .. }, "input_json_delta") => {
                let fragment = text("partial_json");
                input.push_str(&fragment);
                Some(Event::ToolInputDelta {
                    index,
                    partial_json: fragment,
                })
            }
            (Partial::Other { input, .. }, "input_json_delta") => {
                input.push_str(&text("partial_json"));
                None
            }
            (_, other) => {
                tracing::debug!(
                    index,
                    delta = other,
                    "ignoring delta this crate doesn't assemble"
                );
                None
            }
        };
        Ok(event.into_iter().collect())
    }

    fn block_stop(&mut self, data: &Value) -> Result<Vec<Event>, LlmError> {
        let index = index(data)?;
        let partial = self
            .partials
            .get_mut(index)
            .and_then(Option::take)
            .ok_or_else(|| protocol(format!("stop for block {index}, which hasn't started")))?;
        let block = self.finish_block(partial);
        if self.blocks.len() <= index {
            self.blocks.resize_with(index + 1, || None);
        }
        self.blocks[index] = Some(block.clone());
        Ok(vec![Event::BlockStop { index, block }])
    }

    fn finish_block(&self, partial: Partial) -> Block {
        match partial {
            Partial::Text {
                mut start,
                text,
                citations,
            } => {
                start.insert("text".into(), Value::String(text.clone()));
                if !citations.is_empty() {
                    start.insert("citations".into(), Value::Array(citations));
                }
                Block::Text {
                    text,
                    raw: Some(self.raw(start)),
                }
            }
            Partial::Thinking {
                mut start,
                thinking,
                signature,
            } => {
                start.insert("thinking".into(), Value::String(thinking.clone()));
                start.insert("signature".into(), Value::String(signature));
                Block::Reasoning {
                    summary: (!thinking.is_empty()).then_some(thinking),
                    raw: self.raw(start),
                }
            }
            Partial::ToolUse {
                mut start,
                id,
                name,
                input,
            } => {
                let parsed = if input.trim().is_empty() {
                    Ok(Value::Object(Map::new()))
                } else {
                    serde_json::from_str::<Value>(&input)
                };
                let (input, complete) = match parsed {
                    Ok(value @ Value::Object(_)) => (value, true),
                    Ok(_) | Err(_) => (Value::Object(Map::new()), false),
                };
                start.insert("input".into(), input.clone());
                Block::ToolUse {
                    id,
                    name,
                    input,
                    complete,
                    raw: Some(self.raw(start)),
                }
            }
            Partial::Other { mut start, input } => {
                if !input.trim().is_empty() {
                    match serde_json::from_str::<Value>(&input) {
                        Ok(value) => {
                            start.insert("input".into(), value);
                        }
                        Err(e) => tracing::warn!(error = %e, "could not assemble a block's input"),
                    }
                }
                let raw = self.raw(start);
                if raw.json.get("type").and_then(Value::as_str) == Some("redacted_thinking") {
                    Block::Reasoning { summary: None, raw }
                } else {
                    Block::Other { raw }
                }
            }
        }
    }

    fn message_delta(&mut self, data: &Value) -> Result<Vec<Event>, LlmError> {
        let delta = data.get("delta");
        if let Some(reason) = delta
            .and_then(|d| d.get("stop_reason"))
            .and_then(Value::as_str)
        {
            let details = delta
                .and_then(|d| d.get("stop_details"))
                .or_else(|| data.get("stop_details"));
            self.stop = Some(stop_reason(reason, details));
        }
        let mut events = Vec::new();
        if let Some(usage) = data.get("usage") {
            merge_usage(&mut self.usage, usage);
            events.push(Event::Usage(self.usage));
        }
        Ok(events)
    }

    fn message_stop(&mut self) -> Result<Vec<Event>, LlmError> {
        // A response cut off by max tokens ends without closing its last block (seen in
        // real recordings). Close what's open; a tool call that was never closed is never
        // safe to run, whatever the stop reason.
        let open: Vec<(usize, Partial)> = std::mem::take(&mut self.partials)
            .into_iter()
            .enumerate()
            .filter_map(|(i, p)| p.map(|p| (i, p)))
            .collect();
        for (index, partial) in open {
            let mut block = self.finish_block(partial);
            if let Block::ToolUse { complete, .. } = &mut block {
                *complete = false;
            }
            if self.blocks.len() <= index {
                self.blocks.resize_with(index + 1, || None);
            }
            self.blocks[index] = Some(block);
        }
        let stop = self
            .stop
            .take()
            .ok_or_else(|| protocol("message ended without a stop reason"))?;
        let mut content: Vec<Block> = std::mem::take(&mut self.blocks)
            .into_iter()
            .flatten()
            .collect();
        // A response cut off by max tokens or a refusal may contain tool calls whose input
        // looks valid but isn't what the model meant: never run any of them.
        if matches!(stop, StopReason::MaxTokens | StopReason::Refusal { .. }) {
            for block in &mut content {
                if let Block::ToolUse { complete, .. } = block {
                    *complete = false;
                }
            }
        }
        self.done = true;
        Ok(vec![Event::Done(Completion {
            message: Message {
                role: Role::Assistant,
                content,
            },
            stop,
            usage: self.usage,
        })])
    }

    fn raw(&self, json: Map<String, Value>) -> Raw {
        Raw {
            provider: ProviderId::Anthropic,
            model: self.model.clone(),
            credential: self.credential.clone(),
            json: Value::Object(json),
        }
    }
}

fn stop_reason(reason: &str, details: Option<&Value>) -> StopReason {
    match reason {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "stop_sequence" => StopReason::StopSequence,
        "pause_turn" => StopReason::PauseTurn,
        "refusal" => StopReason::Refusal {
            category: details
                .and_then(|d| d.get("category"))
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        other => StopReason::Other {
            reason: other.to_string(),
        },
    }
}

/// Usage arrives in pieces: input and cache counts in `message_start`, the cumulative
/// output count in `message_delta`. Later values replace earlier ones.
fn merge_usage(usage: &mut Usage, value: &Value) {
    let field = |name: &str| value.get(name).and_then(Value::as_u64);
    if let Some(n) = field("input_tokens") {
        usage.input_tokens = n;
    }
    if let Some(n) = field("output_tokens") {
        usage.output_tokens = n;
    }
    if let Some(n) = field("cache_read_input_tokens") {
        usage.cache_read_tokens = n;
    }
    if let Some(n) = field("cache_creation_input_tokens") {
        usage.cache_write_tokens = n;
    }
}

fn index(data: &Value) -> Result<usize, LlmError> {
    data.get("index")
        .and_then(Value::as_u64)
        .map(|i| i as usize)
        .ok_or_else(|| protocol("event without an index"))
}

fn str_field(map: &Map<String, Value>, field: &str) -> String {
    map.get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn protocol(message: impl Into<String>) -> LlmError {
    LlmError::new(ErrorKind::Protocol, message)
}

/// Cases that can't be recorded on demand (a server error mid-stream, a safety refusal,
/// redacted thinking) are tested here with event shapes from Anthropic's documentation.
/// Everything that can be recorded is tested against real recordings in
/// `tests/anthropic.rs`.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feed(events: &[Value]) -> Result<Vec<Event>, LlmError> {
        let mut assembler = Assembler::new("claude-opus-5-5", "cred");
        let mut out = Vec::new();
        for data in events {
            let sse = SseEvent {
                event: data["type"].as_str().unwrap().to_string(),
                data: data.to_string(),
            };
            out.extend(assembler.handle(&sse)?);
        }
        Ok(out)
    }

    fn start() -> Value {
        json!({"type": "message_start", "message": {"id": "msg_1", "model": "claude-opus-5-5", "usage": {"input_tokens": 3}}})
    }

    fn stop(reason: &str) -> Value {
        json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 2}})
    }

    fn done(events: &[Event]) -> &Completion {
        match events.last() {
            Some(Event::Done(c)) => c,
            other => panic!("expected Done, got {other:?}"),
        }
    }

    #[test]
    fn refusal_category_comes_from_stop_details() {
        let events = feed(&[
            start(),
            json!({"type": "message_delta",
                   "delta": {"stop_reason": "refusal",
                             "stop_details": {"type": "refusal", "category": "cyber", "explanation": "x"}}}),
            json!({"type": "message_stop"}),
        ])
        .unwrap();
        assert_eq!(
            done(&events).stop,
            StopReason::Refusal {
                category: Some("cyber".into())
            }
        );
    }

    #[test]
    fn refusal_disables_tool_calls_that_parsed() {
        let events = feed(&[
            start(),
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "tool_use", "id": "t1", "name": "bash", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "input_json_delta", "partial_json": "{\"command\": \"ls\"}"}}),
            json!({"type": "content_block_stop", "index": 0}),
            stop("refusal"),
            json!({"type": "message_stop"}),
        ])
        .unwrap();
        assert!(matches!(
            &done(&events).message.content[..],
            [Block::ToolUse {
                complete: false,
                ..
            }]
        ));
    }

    #[test]
    fn mid_stream_error_events_are_classified() {
        let err = feed(&[
            start(),
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        ])
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Overloaded);
        assert!(err.retryable());
    }

    #[test]
    fn redacted_thinking_is_reasoning_without_a_summary() {
        let events = feed(&[
            start(),
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "redacted_thinking", "data": "ZW5j"}}),
            json!({"type": "content_block_stop", "index": 0}),
            stop("end_turn"),
            json!({"type": "message_stop"}),
        ])
        .unwrap();
        match &done(&events).message.content[..] {
            [Block::Reasoning { summary: None, raw }] => assert_eq!(raw.json["data"], "ZW5j"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn citations_are_assembled_into_the_text_block() {
        let citation = json!({"type": "web_search_result_location", "url": "https://example.com", "cited_text": "x"});
        let events = feed(&[
            start(),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": "", "citations": []}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "citations_delta", "citation": citation}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Cited."}}),
            json!({"type": "content_block_stop", "index": 0}),
            stop("end_turn"),
            json!({"type": "message_stop"}),
        ])
        .unwrap();
        match &done(&events).message.content[..] {
            [
                Block::Text {
                    text,
                    raw: Some(raw),
                },
            ] => {
                assert_eq!(text, "Cited.");
                assert_eq!(raw.json["citations"], json!([citation]));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn malformed_streams_are_protocol_errors() {
        let no_stop_reason = feed(&[start(), json!({"type": "message_stop"})]);
        assert_eq!(no_stop_reason.unwrap_err().kind, ErrorKind::Protocol);

        let delta_before_start = feed(&[
            start(),
            json!({"type": "content_block_delta", "index": 4, "delta": {"type": "text_delta", "text": "x"}}),
        ]);
        assert_eq!(delta_before_start.unwrap_err().kind, ErrorKind::Protocol);
    }

    #[test]
    fn a_tool_call_left_open_is_closed_and_never_runnable() {
        let events = feed(&[
            start(),
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "tool_use", "id": "t1", "name": "bash", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "input_json_delta", "partial_json": "{\"command\": \"ls\"}"}}),
            // No content_block_stop, and a stop reason that would otherwise allow running it.
            stop("tool_use"),
            json!({"type": "message_stop"}),
        ])
        .unwrap();
        match &done(&events).message.content[..] {
            [
                Block::ToolUse {
                    input, complete, ..
                },
            ] => {
                assert_eq!(input, &json!({"command": "ls"}));
                assert!(!complete);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
