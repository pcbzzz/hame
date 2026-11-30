//! Turning Responses stream events into canonical [`Event`]s and a complete message.
//!
//! Each output item becomes one block, built from the finished item in
//! `response.output_item.done` (its reasoning `encrypted_content` is only complete there)
//! and kept as raw JSON so it replays exactly: a message as text, a function call as a tool
//! call, reasoning as reasoning, anything else as an unmodelled block.

use hame_proto::conversation::{ApiFormat, Block, Message, Raw, Role, StopReason, Usage};
use serde_json::{Map, Value};

use super::api::{Response, StreamEvent, UsageBody};
use crate::provider::LlmError;
use crate::sse::StreamAssembler;
use crate::types::{BlockKind, Completion, Event};

#[derive(Debug)]
pub(crate) struct Assembler {
    model: String,
    /// The provider's name, recorded on every block.
    provider: String,
    blocks: Vec<Option<Block>>,
    /// The reply included a refusal.
    refused: bool,
    done: bool,
}

impl Assembler {
    pub(crate) fn new(model: impl Into<String>, provider: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            provider: provider.into(),
            blocks: Vec::new(),
            refused: false,
            done: false,
        }
    }

    fn item_added(&mut self, index: usize, item: &Map<String, Value>) -> Vec<Event> {
        let kind = match str_field(item, "type").as_str() {
            "message" => BlockKind::Text,
            "reasoning" => BlockKind::Reasoning,
            "function_call" => BlockKind::ToolUse {
                id: str_field(item, "call_id"),
                name: str_field(item, "name"),
            },
            other => BlockKind::Other(other.to_string()),
        };

        vec![Event::BlockStart { index, kind }]
    }

    fn item_done(&mut self, index: usize, item: Map<String, Value>) -> Vec<Event> {
        let block = self.block(item);
        if self.blocks.len() <= index {
            self.blocks.resize_with(index + 1, || None);
        }
        self.blocks[index] = Some(block.clone());

        vec![Event::BlockStop { index, block }]
    }

    /// The block for a finished output item.
    fn block(&mut self, item: Map<String, Value>) -> Block {
        let parts = |field: &str| -> Vec<Value> {
            item.get(field)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };

        match str_field(&item, "type").as_str() {
            "message" => {
                let mut text = String::new();
                for part in parts("content") {
                    match part["type"].as_str() {
                        Some("output_text") => text.push_str(part["text"].as_str().unwrap_or("")),
                        Some("refusal") => {
                            self.refused = true;
                            text.push_str(part["refusal"].as_str().unwrap_or(""));
                        }
                        _ => {}
                    }
                }
                Block::Text {
                    text,
                    raw: Some(self.raw(item)),
                }
            }
            "function_call" => {
                let parsed = serde_json::from_str::<Value>(&str_field(&item, "arguments"));
                let finished = item.get("status").and_then(Value::as_str) != Some("incomplete");
                let (input, complete) = match parsed {
                    Ok(value @ Value::Object(_)) => (value, finished),
                    Ok(_) | Err(_) => (Value::Object(Map::new()), false),
                };
                Block::ToolUse {
                    id: str_field(&item, "call_id"),
                    name: str_field(&item, "name"),
                    input,
                    complete,
                    raw: Some(self.raw(item)),
                }
            }
            "reasoning" => {
                let summary: Vec<String> = parts("summary")
                    .iter()
                    .filter_map(|part| part["text"].as_str().map(str::to_string))
                    .collect();
                Block::Reasoning {
                    summary: (!summary.is_empty()).then(|| summary.join("\n\n")),
                    raw: self.raw(item),
                }
            }
            _ => Block::Other {
                raw: self.raw(item),
            },
        }
    }

    /// The response ended, completed or cut short: the finished message, with every tool
    /// call disabled if it was cut off or refused.
    fn finish(&mut self, response: Response, incomplete: bool) -> Vec<Event> {
        let mut content: Vec<Block> = std::mem::take(&mut self.blocks)
            .into_iter()
            .flatten()
            .collect();
        let reason = response.incomplete_details.and_then(|d| d.reason);
        let stop = match (incomplete, reason.as_deref()) {
            (true, Some("max_output_tokens")) => StopReason::MaxTokens,
            (true, Some("content_filter")) => StopReason::Refusal {
                category: Some("content_filter".into()),
            },
            (true, reason) => StopReason::Other {
                reason: reason.unwrap_or("incomplete").to_string(),
            },
            (false, _) if self.refused => StopReason::Refusal { category: None },
            (false, _) if content.iter().any(|b| matches!(b, Block::ToolUse { .. })) => {
                StopReason::ToolUse
            }
            (false, _) => StopReason::EndTurn,
        };
        if matches!(stop, StopReason::MaxTokens | StopReason::Refusal { .. }) {
            for block in &mut content {
                if let Block::ToolUse { complete, .. } = block {
                    *complete = false;
                }
            }
        }
        let usage = response.usage.map(|u| u.normalized()).unwrap_or_default();
        self.done = true;

        vec![
            Event::Usage(usage),
            Event::Done(Completion {
                message: Message {
                    role: Role::Assistant,
                    content,
                },
                stop,
                usage,
            }),
        ]
    }

    fn raw(&self, json: Map<String, Value>) -> Raw {
        Raw {
            api: ApiFormat::OpenAiResponses,
            provider: self.provider.clone(),
            model: self.model.clone(),
            json: Value::Object(json),
        }
    }
}

impl StreamAssembler for Assembler {
    fn handle(&mut self, data: &str) -> Result<Vec<Event>, LlmError> {
        let event: StreamEvent = serde_json::from_str(data)
            .map_err(|e| LlmError::protocol(format!("invalid stream event: {e}")))?;

        let events = match event {
            StreamEvent::Created { response } => {
                if let Some(model) = response.model {
                    self.model = model;
                }
                vec![Event::MessageStart {
                    id: response.id,
                    model: self.model.clone(),
                }]
            }
            StreamEvent::OutputItemAdded { output_index, item } => {
                self.item_added(output_index, &item)
            }
            StreamEvent::OutputItemDone { output_index, item } => {
                self.item_done(output_index, item)
            }
            StreamEvent::OutputTextDelta {
                output_index,
                delta,
            }
            | StreamEvent::RefusalDelta {
                output_index,
                delta,
            } => vec![Event::TextDelta {
                index: output_index,
                text: delta,
            }],
            StreamEvent::FunctionCallArgumentsDelta {
                output_index,
                delta,
            } => vec![Event::ToolInputDelta {
                index: output_index,
                partial_json: delta,
            }],
            // Summary parts are separate paragraphs.
            StreamEvent::ReasoningSummaryPartAdded {
                output_index,
                summary_index,
            } if summary_index > 0 => vec![Event::ReasoningDelta {
                index: output_index,
                text: "\n\n".into(),
            }],
            StreamEvent::ReasoningSummaryTextDelta {
                output_index,
                delta,
            } => vec![Event::ReasoningDelta {
                index: output_index,
                text: delta,
            }],
            StreamEvent::Completed { response } => self.finish(response, false),
            StreamEvent::Incomplete { response } => self.finish(response, true),
            StreamEvent::Failed { response } => {
                return Err(match response.error {
                    Some(error) => error.into(),
                    None => LlmError::protocol("the response failed without an error"),
                });
            }
            StreamEvent::Error { code, message } => {
                return Err(super::api::ErrorObject {
                    message,
                    code,
                    error_type: None,
                }
                .into());
            }
            StreamEvent::ReasoningSummaryPartAdded { .. } | StreamEvent::Other => Vec::new(),
        };

        Ok(events)
    }

    fn is_done(&self) -> bool {
        self.done
    }
}

impl UsageBody {
    /// In [`Usage`]'s terms, where input counts don't overlap: OpenAI's `input_tokens`
    /// includes the cached ones.
    fn normalized(&self) -> Usage {
        let cached = self.input_tokens_details.cached_tokens;
        let written = self.input_tokens_details.cache_write_tokens;

        Usage {
            input_tokens: self.input_tokens.saturating_sub(cached + written),
            output_tokens: self.output_tokens,
            cache_read_tokens: cached,
            cache_write_tokens: written,
        }
    }
}

fn str_field(map: &Map<String, Value>, field: &str) -> String {
    map.get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Stream events here follow the shapes in OpenAI's API reference and its SDK's generated
/// types; no recording exists yet.
#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::provider::ErrorKind;

    fn feed(events: &[Value]) -> Result<Vec<Event>, LlmError> {
        let mut assembler = Assembler::new("gpt-6.2-astra", "openai");
        let mut out = Vec::new();
        for data in events {
            out.extend(assembler.handle(&data.to_string())?);
        }

        Ok(out)
    }

    fn created() -> Value {
        json!({"type": "response.created", "sequence_number": 0,
               "response": {"id": "resp_1", "model": "gpt-6.2-astra", "status": "in_progress"}})
    }

    fn completed(usage: Value) -> Value {
        json!({"type": "response.completed", "sequence_number": 99,
               "response": {"id": "resp_1", "status": "completed", "usage": usage}})
    }

    fn usage() -> Value {
        json!({"input_tokens": 10, "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
               "output_tokens": 5, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 15})
    }

    fn done(events: &[Event]) -> &Completion {
        match events.last() {
            Some(Event::Done(c)) => c,
            other => panic!("expected Done, got {other:?}"),
        }
    }

    fn call(id: &str, arguments: &str, status: &str) -> Value {
        json!({"type": "function_call", "id": "fc_1", "call_id": id, "name": "get_weather",
               "arguments": arguments, "status": status})
    }

    #[test]
    fn a_text_reply_streams_its_deltas_and_keeps_the_finished_item_raw() {
        let message = json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                             "content": [{"type": "output_text", "text": "Hello there", "annotations": []}]});

        let events = feed(&[
            created(),
            json!({"type": "response.output_item.added", "output_index": 0, "sequence_number": 1,
                   "item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "in_progress", "content": []}}),
            json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
                   "content_index": 0, "delta": "Hello", "logprobs": [], "sequence_number": 2}),
            json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
                   "content_index": 0, "delta": " there", "logprobs": [], "sequence_number": 3}),
            json!({"type": "response.output_item.done", "output_index": 0, "sequence_number": 4, "item": message}),
            completed(usage()),
        ])
        .unwrap();

        let deltas: String = events
            .iter()
            .filter_map(|e| match e {
                Event::TextDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, "Hello there");
        let completion = done(&events);
        assert_eq!(completion.stop, StopReason::EndTurn);
        match &completion.message.content[..] {
            [
                Block::Text {
                    text,
                    raw: Some(raw),
                },
            ] => {
                assert_eq!(text, "Hello there");
                assert_eq!(raw.api, ApiFormat::OpenAiResponses);
                assert_eq!(raw.json, message);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Counting cached input twice would overstate every cached turn's cost.
    #[test]
    fn cached_input_is_counted_once() {
        let usage = json!({"input_tokens": 100,
                           "input_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 30},
                           "output_tokens": 7, "output_tokens_details": {"reasoning_tokens": 3},
                           "total_tokens": 107});

        let events = feed(&[created(), completed(usage)]).unwrap();

        assert_eq!(
            done(&events).usage,
            Usage {
                input_tokens: 10,
                output_tokens: 7,
                cache_read_tokens: 60,
                cache_write_tokens: 30,
            }
        );
    }

    #[test]
    fn a_function_call_becomes_a_runnable_tool_call() {
        let events = feed(&[
            created(),
            json!({"type": "response.output_item.added", "output_index": 0, "sequence_number": 1,
                   "item": call("call_1", "", "in_progress")}),
            json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1",
                   "output_index": 0, "delta": "{\"city\":", "sequence_number": 2}),
            json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1",
                   "output_index": 0, "delta": "\"Oslo\"}", "sequence_number": 3}),
            json!({"type": "response.output_item.done", "output_index": 0, "sequence_number": 4,
                   "item": call("call_1", "{\"city\":\"Oslo\"}", "completed")}),
            completed(usage()),
        ])
        .unwrap();

        assert!(events.contains(&Event::BlockStart {
            index: 0,
            kind: BlockKind::ToolUse {
                id: "call_1".into(),
                name: "get_weather".into()
            }
        }));
        let completion = done(&events);
        assert_eq!(completion.stop, StopReason::ToolUse);
        assert!(matches!(
            &completion.message.content[..],
            [Block::ToolUse { id, input, complete: true, .. }]
                if id == "call_1" && input == &json!({"city": "Oslo"})
        ));
    }

    /// A call cut off by the output limit may parse yet not be what the model meant.
    #[test]
    fn tool_calls_in_a_response_cut_off_by_the_output_limit_never_run() {
        let events = feed(&[
            created(),
            json!({"type": "response.output_item.done", "output_index": 0, "sequence_number": 1,
                   "item": call("call_1", "{\"city\":\"Oslo\"}", "completed")}),
            json!({"type": "response.incomplete", "sequence_number": 2,
                   "response": {"id": "resp_1", "status": "incomplete",
                                "incomplete_details": {"reason": "max_output_tokens"}, "usage": usage()}}),
        ])
        .unwrap();

        let completion = done(&events);
        assert_eq!(completion.stop, StopReason::MaxTokens);
        assert!(matches!(
            &completion.message.content[..],
            [Block::ToolUse {
                complete: false,
                ..
            }]
        ));
    }

    /// The reasoning sent back must be the finished item: the one in `output_item.added`
    /// may hold only part of `encrypted_content`.
    #[test]
    fn reasoning_keeps_the_finished_items_encrypted_content_and_summary() {
        let reasoning = |encrypted: &str, summary: Value| json!({"type": "reasoning", "id": "rs_1", "summary": summary, "encrypted_content": encrypted});

        let events = feed(&[
            created(),
            json!({"type": "response.output_item.added", "output_index": 0, "sequence_number": 1,
                   "item": reasoning("partial", json!([]))}),
            json!({"type": "response.reasoning_summary_part.added", "item_id": "rs_1", "output_index": 0,
                   "summary_index": 0, "part": {"type": "summary_text", "text": ""}, "sequence_number": 2}),
            json!({"type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "output_index": 0,
                   "summary_index": 0, "delta": "First", "sequence_number": 3}),
            json!({"type": "response.reasoning_summary_part.added", "item_id": "rs_1", "output_index": 0,
                   "summary_index": 1, "part": {"type": "summary_text", "text": ""}, "sequence_number": 4}),
            json!({"type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "output_index": 0,
                   "summary_index": 1, "delta": "Second", "sequence_number": 5}),
            json!({"type": "response.output_item.done", "output_index": 0, "sequence_number": 6,
                   "item": reasoning("complete", json!([{"type": "summary_text", "text": "First"},
                                                        {"type": "summary_text", "text": "Second"}]))}),
            completed(usage()),
        ])
        .unwrap();

        let streamed: String = events
            .iter()
            .filter_map(|e| match e {
                Event::ReasoningDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, "First\n\nSecond");
        match &done(&events).message.content[..] {
            [Block::Reasoning { summary, raw }] => {
                assert_eq!(summary.as_deref(), Some("First\n\nSecond"));
                assert_eq!(raw.json["encrypted_content"], "complete");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_refusal_stops_as_a_refusal() {
        let message = json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                             "content": [{"type": "refusal", "refusal": "I can't help with that."}]});

        let events = feed(&[
            created(),
            json!({"type": "response.output_item.done", "output_index": 0, "sequence_number": 1, "item": message}),
            completed(usage()),
        ])
        .unwrap();

        assert_eq!(done(&events).stop, StopReason::Refusal { category: None });
    }

    #[test]
    fn errors_mid_stream_are_classified() {
        let limited = feed(&[
            created(),
            json!({"type": "error", "code": "rate_limit_exceeded", "message": "slow down",
                   "param": null, "sequence_number": 1}),
        ])
        .unwrap_err();
        let failed = feed(&[
            created(),
            json!({"type": "response.failed", "sequence_number": 1,
                   "response": {"id": "resp_1", "status": "failed",
                                "error": {"code": "server_error", "message": "oops"}}}),
        ])
        .unwrap_err();

        assert_eq!(limited.kind, ErrorKind::RateLimited);
        assert!(limited.retryable());
        assert_eq!(failed.kind, ErrorKind::Server);
        assert_eq!(failed.message, "oops");
    }
}
