//! The Anthropic adapter against real recorded streams, replayed through a local fake
//! server. Recordings live in `tests/fixtures/anthropic/` and are made with
//! `examples/record.rs`. Assertions check structure (stop reasons, block kinds, signatures,
//! exact replay), not exact model wording, so re-recording doesn't break them.

mod support;

use std::path::PathBuf;
use std::time::Duration;

use std::sync::Arc;

use futures_util::StreamExt;
use hame_llm::anthropic::{self, api::MessagesRequest};
use hame_llm::{BlockKind, Completion, Connector, ErrorKind, Event, LlmError, Provider, Request};
use hame_proto::control::provider::{ProviderInfo, ProviderType, Secret};
use hame_proto::conversation::{Block, Message, Role, StopReason, ToolDef};
use serde_json::{Value, json};
use support::{FakeServer, Reply};

/// The provider name blocks are tagged with.
const PROVIDER: &str = "test-provider";

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/anthropic")
        .join(format!("{name}.sse"));
    std::fs::read(&path).unwrap_or_else(|_| {
        panic!(
            "missing recording {}; record it with \
             `ANTHROPIC_API_KEY=... cargo run -p hame-llm --example record {name}`",
            path.display()
        )
    })
}

fn adapter(server: &FakeServer) -> Arc<dyn Provider> {
    connect(PROVIDER, Some(&server.base_url), "sk-test")
}

/// An Anthropic provider named `name`, at `url` if given.
fn connect(name: &str, url: Option<&str>, key: &str) -> Arc<dyn Provider> {
    let provider = ProviderInfo {
        name: name.into(),
        provider_type: ProviderType::Anthropic,
        url: url.map(Into::into),
        hint: None,
        added_at: 0,
    };

    Connector::new()
        .unwrap()
        .connect(&provider, Some(&Secret::new(key)))
        .unwrap()
}

/// The request body the adapter would send, as JSON.
fn body(request: &Request, provider: &str) -> Value {
    serde_json::to_value(MessagesRequest::new(request, provider).unwrap()).unwrap()
}

fn weather_tool() -> ToolDef {
    ToolDef {
        name: "get_weather".into(),
        description: "Weather".into(),
        input_schema: json!({"type": "object", "properties": {"city": {"type": "string"}}}),
        deferred: false,
    }
}

fn request(messages: Vec<Message>) -> Request {
    Request {
        model: "claude-opus-5-5".into(),
        system: Some("Be brief.".into()),
        messages,
        tools: vec![weather_tool()],
        reasoning: None,
        max_tokens: 64_000,
        attachments: Default::default(),
        compact: None,
    }
}

/// Streams raw bytes through the adapter and collects every event (or the first error).
async fn run_bytes(body: Vec<u8>, chunk: usize) -> (Vec<Event>, Option<LlmError>) {
    let server = FakeServer::start(Reply::Sse { body, chunk }).await;
    let adapter = adapter(&server);
    let mut stream = adapter
        .stream(&request(vec![Message::user_text("hi")]))
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(item) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("stream stalled")
    {
        match item {
            Ok(event) => events.push(event),
            Err(e) => return (events, Some(e)),
        }
    }
    (events, None)
}

async fn run(name: &str, chunk: usize) -> (Vec<Event>, Option<LlmError>) {
    run_bytes(fixture(name), chunk).await
}

fn completion(events: &[Event]) -> &Completion {
    match events.last() {
        Some(Event::Done(c)) => c,
        other => panic!("expected Done last, got {other:?}"),
    }
}

fn block_types(body: &Value, message: usize) -> Vec<String> {
    body["messages"][message]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["type"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn requests_carry_the_key_and_version_and_never_sampling_parameters() {
    let server = FakeServer::start(Reply::Sse {
        body: fixture("text"),
        chunk: 4096,
    })
    .await;
    let adapter = adapter(&server);
    let mut stream = adapter
        .stream(&request(vec![Message::user_text("hi")]))
        .await
        .unwrap();
    while stream.next().await.is_some() {}

    let captured = &server.requests()[0];
    assert_eq!(captured.path, "/v1/messages");
    assert_eq!(captured.headers["x-api-key"], "sk-test");
    assert_eq!(captured.headers["anthropic-version"], "2026-10-21");
    let body: Value = serde_json::from_str(&captured.body).unwrap();
    assert_eq!(
        body,
        json!({
            "model": "claude-opus-5-5",
            "max_tokens": 64000,
            "stream": true,
            "cache_control": {"type": "ephemeral"},
            "system": "Be brief.",
            "tools": [{
                "name": "get_weather",
                "description": "Weather",
                "input_schema": {"type": "object", "properties": {"city": {"type": "string"}}},
                "eager_input_streaming": true,
            }],
            // No level chosen, so no effort: the model's own default applies.
            "thinking": {"type": "adaptive", "display": "summarized"},
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
        })
    );
    for banned in ["temperature", "top_p", "top_k"] {
        assert!(
            body.get(banned).is_none(),
            "{banned} is rejected by this API version"
        );
    }
}

#[tokio::test]
async fn a_text_reply_assembles_from_exactly_its_deltas() {
    let (events, err) = run("text", 4096).await;
    assert!(err.is_none(), "{err:?}");
    assert!(matches!(
        &events[0],
        Event::MessageStart { id: Some(_), .. }
    ));
    let deltas: String = events
        .iter()
        .filter_map(|e| match e {
            Event::TextDelta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let done = completion(&events);
    assert_eq!(done.stop, StopReason::EndTurn);
    assert!(done.usage.input_tokens > 0 && done.usage.output_tokens > 0);
    let text: String = done
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(!text.is_empty());
    assert_eq!(
        text, deltas,
        "the assembled text is exactly the streamed deltas"
    );
}

#[tokio::test]
async fn chunking_never_changes_the_result() {
    let (whole, _) = run("thinking_tool", 1 << 20).await;
    for chunk in [1, 3, 17, 200] {
        let (events, err) = run("thinking_tool", chunk).await;
        assert!(err.is_none(), "chunk {chunk}: {err:?}");
        assert_eq!(completion(&events), completion(&whole), "chunk {chunk}");
    }
}

#[tokio::test]
async fn a_thinking_reply_keeps_its_signature_and_its_tool_call_runnable() {
    let (events, err) = run("thinking_tool", 64).await;
    assert!(err.is_none(), "{err:?}");
    let done = completion(&events);
    assert_eq!(done.stop, StopReason::ToolUse);

    let reasoning: Vec<_> = done
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::Reasoning { raw, .. } => Some(raw),
            _ => None,
        })
        .collect();
    assert!(
        !reasoning.is_empty(),
        "the recording should contain thinking; re-record thinking_tool"
    );
    for raw in &reasoning {
        if raw.json["type"] == "thinking" {
            assert!(
                raw.json["signature"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty()),
                "thinking blocks must keep their signature"
            );
        }
        assert_eq!(raw.provider, PROVIDER);
    }

    let index = done
        .message
        .content
        .iter()
        .position(|b| matches!(b, Block::ToolUse { .. }))
        .expect("a tool call");
    let Block::ToolUse {
        id,
        name,
        input,
        complete,
        ..
    } = &done.message.content[index]
    else {
        unreachable!()
    };
    assert_eq!(name, "get_weather");
    assert!(input["city"].is_string(), "input: {input}");
    assert!(*complete);
    assert!(events.contains(&Event::BlockStart {
        index,
        kind: BlockKind::ToolUse {
            id: id.clone(),
            name: name.clone()
        }
    }));
}

/// The core replay guarantee: an assembled reply goes back to the API as exactly the
/// blocks Anthropic sent, and the same history always serializes to the same bytes.
#[tokio::test]
async fn replies_replay_exactly_and_deterministically() {
    let (events, _) = run("thinking_tool", 64).await;
    let reply = completion(&events).message.clone();
    let tool_id = reply
        .content
        .iter()
        .find_map(|b| match b {
            Block::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .unwrap();
    let raws: Vec<Value> = reply
        .content
        .iter()
        .map(|b| b.raw().unwrap().json.clone())
        .collect();
    let history = vec![
        Message::user_text("hi"),
        reply,
        Message {
            role: Role::User,
            content: vec![Block::ToolResult {
                tool_use_id: tool_id.clone(),
                content: vec![Block::text("sunny")],
                is_error: false,
            }],
        },
    ];
    let first = body(&request(history.clone()), PROVIDER);
    let second = body(&request(history), PROVIDER);
    assert_eq!(
        first.to_string(),
        second.to_string(),
        "serialization must be byte-stable"
    );
    assert_eq!(first["messages"][1]["role"], "assistant");
    assert_eq!(first["messages"][1]["content"], Value::Array(raws));
    assert_eq!(
        first["messages"][2]["content"][0],
        json!({"type": "tool_result", "tool_use_id": tool_id, "content": [{"type": "text", "text": "sunny"}]})
    );
}

#[tokio::test]
async fn reasoning_from_another_provider_is_not_sent() {
    let (events, _) = run("thinking_tool", 64).await;
    let reply = completion(&events).message.clone();
    let body = body(
        &request(vec![Message::user_text("hi"), reply]),
        "other-account",
    );
    let types = block_types(&body, 1);
    assert!(!types.iter().any(|t| t.contains("thinking")), "{types:?}");
    assert!(types.contains(&"tool_use".to_string()));
}

#[tokio::test]
async fn tool_calls_cut_off_by_max_tokens_are_incomplete() {
    let (events, err) = run("max_tokens_tool", 64).await;
    assert!(err.is_none(), "{err:?}");
    let done = completion(&events);
    assert_eq!(done.stop, StopReason::MaxTokens);
    let tools: Vec<bool> = done
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::ToolUse { complete, .. } => Some(*complete),
            _ => None,
        })
        .collect();
    assert!(
        !tools.is_empty(),
        "the recording should be cut off inside a tool call; re-record max_tokens_tool"
    );
    assert!(tools.iter().all(|c| !c), "no cut-off tool call may run");
}

#[tokio::test]
async fn web_search_blocks_are_kept_and_replayed() {
    let (events, err) = run("web_search", 64).await;
    assert!(err.is_none(), "{err:?}");
    let done = completion(&events);
    assert_eq!(done.stop, StopReason::EndTurn);
    let others: Vec<&str> = done
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::Other { raw } => raw.json["type"].as_str(),
            _ => None,
        })
        .collect();
    assert!(others.contains(&"server_tool_use"), "{others:?}");
    assert!(others.contains(&"web_search_tool_result"), "{others:?}");
    // Server-side tool calls stream their input in fragments; it must be assembled.
    let server_inputs: Vec<&Value> = done
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::Other { raw } if raw.json["type"] == "server_tool_use" => {
                Some(&raw.json["input"])
            }
            _ => None,
        })
        .collect();
    assert!(
        server_inputs
            .iter()
            .all(|i| i.as_object().is_some_and(|o| !o.is_empty())),
        "server tool inputs: {server_inputs:?}"
    );

    let original: Vec<String> = done
        .message
        .content
        .iter()
        .map(|b| b.raw().unwrap().json["type"].as_str().unwrap().to_string())
        .collect();
    let body = body(
        &request(vec![Message::user_text("hi"), done.message.clone()]),
        PROVIDER,
    );
    assert_eq!(block_types(&body, 1), original);
}

#[tokio::test]
async fn parallel_tool_calls_are_all_assembled() {
    let (events, err) = run("parallel_tools", 64).await;
    assert!(err.is_none(), "{err:?}");
    let done = completion(&events);
    assert_eq!(done.stop, StopReason::ToolUse);
    let calls: Vec<(&String, &Value, bool)> = done
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::ToolUse {
                id,
                input,
                complete,
                ..
            } => Some((id, input, *complete)),
            _ => None,
        })
        .collect();
    assert!(
        calls.len() >= 2,
        "the recording should have several parallel calls; re-record parallel_tools"
    );
    let mut ids: Vec<&String> = calls.iter().map(|(id, _, _)| *id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), calls.len(), "every call has its own id");
    for (_, input, complete) in &calls {
        assert!(complete);
        assert!(input["city"].is_string(), "input: {input}");
    }
}

#[tokio::test]
async fn citations_are_kept_and_replayed() {
    let (events, err) = run("citations", 64).await;
    assert!(err.is_none(), "{err:?}");
    let done = completion(&events);
    let cited: Vec<&Value> = done
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::Text { raw: Some(raw), .. } => raw.json.get("citations"),
            _ => None,
        })
        .filter(|c| c.as_array().is_some_and(|a| !a.is_empty()))
        .collect();
    assert!(
        !cited.is_empty(),
        "the recording should contain citations; re-record citations"
    );
    let body = body(
        &request(vec![Message::user_text("hi"), done.message.clone()]),
        PROVIDER,
    );
    let replayed: Vec<&Value> = body["messages"][1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b.get("citations"))
        .filter(|c| c.as_array().is_some_and(|a| !a.is_empty()))
        .collect();
    assert_eq!(replayed, cited, "citations go back exactly as received");
}

/// The real-world check of the replay guarantee: the recorder built the next turn of the
/// `thinking_tool` conversation with this crate and the real API accepted it (signatures
/// included). Here we check the adapter still builds exactly that request.
#[tokio::test]
async fn the_adapter_still_builds_the_replay_the_real_api_accepted() {
    let (events, err) = run("followup", 64).await;
    assert!(err.is_none(), "{err:?}");
    completion(&events);

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/anthropic/followup.request.json");
    let sent: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let assistant = &sent["messages"][1];
    assert_eq!(assistant["role"], "assistant");
    let has_signed_thinking =
        assistant["content"].as_array().unwrap().iter().any(|b| {
            b["type"] == "thinking" && b["signature"].as_str().is_some_and(|s| !s.is_empty())
        });
    assert!(
        has_signed_thinking,
        "the accepted request replayed a signed thinking block"
    );

    // The recorder tags blocks with the "recording" provider.
    let reply = anthropic::assemble(&fixture("thinking_tool"), "claude-sonnet-5-5", "recording")
        .await
        .unwrap();
    let rebuilt = body(
        &request(vec![Message::user_text("hi"), reply.message]),
        "recording",
    );
    assert_eq!(
        rebuilt["messages"][1], *assistant,
        "the adapter no longer replays the reply the way the API accepted it \
         (if thinking_tool was re-recorded alone, record it again: followup is recorded with it)"
    );
}

#[tokio::test]
async fn a_stream_that_ends_early_is_a_network_error() {
    // A real recording cut off after its first text delta.
    let full = String::from_utf8(fixture("text")).unwrap();
    let delta = full
        .find("event: content_block_delta")
        .expect("a text delta");
    let end = delta + full[delta..].find("\n\n").unwrap() + 2;
    let (events, err) = run_bytes(full.as_bytes()[..end].to_vec(), 64).await;
    assert!(!events.iter().any(|e| matches!(e, Event::Done(_))));
    let err = err.expect("an error");
    assert_eq!(err.kind, ErrorKind::Network);
    assert!(err.retryable());
}

/// Every recording assembles into a completion, whatever chunk size it arrives in.
#[tokio::test]
async fn every_recording_assembles() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/anthropic");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.file_name()
                .to_string_lossy()
                .strip_suffix(".sse")
                .map(str::to_string)
        })
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no recordings in {}", dir.display());
    for name in names {
        let (events, err) = run(&name, 97).await;
        assert!(err.is_none(), "{name}: {err:?}");
        completion(&events);
    }
}

async fn http_error(code: u16, headers: Vec<(&'static str, String)>, body: &str) -> LlmError {
    let server = FakeServer::start(Reply::Status {
        code,
        headers,
        body: body.to_string(),
    })
    .await;
    match adapter(&server)
        .stream(&request(vec![Message::user_text("hi")]))
        .await
    {
        Ok(_) => panic!("expected an HTTP error"),
        Err(error) => error,
    }
}

/// HTTP errors can't be recorded on demand; bodies follow Anthropic's documented format.
#[tokio::test]
async fn http_errors_are_classified() {
    let rate = http_error(
        429,
        vec![("retry-after", "7".into())],
        r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow"}}"#,
    )
    .await;
    assert_eq!(
        (rate.kind, rate.status),
        (ErrorKind::RateLimited, Some(429))
    );
    assert_eq!(rate.retry_after, Some(Duration::from_secs(7)));

    let busy = http_error(
        529,
        vec![],
        r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
    )
    .await;
    assert!(busy.retryable());

    let bad = http_error(
        400,
        vec![],
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"no"}}"#,
    )
    .await;
    assert_eq!(bad.kind, ErrorKind::InvalidRequest);
    assert_eq!(bad.message, "no");
    assert!(!bad.retryable());
}

#[tokio::test]
async fn verifying_a_key_uses_the_free_models_call() {
    let ok = FakeServer::start(Reply::Status {
        code: 200,
        headers: vec![],
        body: r#"{"data":[],"has_more":false}"#.into(),
    })
    .await;
    adapter(&ok).verify().await.unwrap();
    let captured = &ok.requests()[0];
    assert_eq!(captured.path, "/v1/models?limit=1");
    assert_eq!(captured.headers["x-api-key"], "sk-test");
    assert_eq!(captured.headers["anthropic-version"], "2026-10-21");

    let rejected = FakeServer::start(Reply::Status {
        code: 401,
        headers: vec![],
        body: r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#.into(),
    })
    .await;
    let err = adapter(&rejected).verify().await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Authentication);
}

/// A model list read wrong would size requests and offer reasoning levels wrongly. The body
/// follows the documented shape of `GET /v1/models`.
#[tokio::test]
async fn the_model_list_gives_each_models_limits_and_levels_in_order() {
    let server = FakeServer::start(Reply::Status {
        code: 200,
        headers: vec![],
        body: json!({
            "data": [{
                "type": "model",
                "id": "claude-opus-5-5",
                "display_name": "Claude Opus 5.5",
                "created_at": "2026-10-01T00:00:00Z",
                "max_input_tokens": 1000000,
                "max_tokens": 128000,
                "capabilities": {
                    "effort": {
                        "supported": true,
                        "low": {"supported": true},
                        "medium": {"supported": true},
                        "high": {"supported": true},
                        "xhigh": {"supported": false},
                        "max": {"supported": true}
                    }
                }
            }],
            "has_more": false,
            "first_id": "claude-opus-5-5",
            "last_id": "claude-opus-5-5"
        })
        .to_string(),
    })
    .await;

    let models = adapter(&server).models().await.unwrap();

    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "claude-opus-5-5");
    assert_eq!(models[0].context_window, Some(1_000_000));
    assert_eq!(models[0].max_output_tokens, Some(128_000));
    assert_eq!(models[0].reasoning_levels, ["low", "medium", "high", "max"]);
    assert_eq!(server.requests()[0].path, "/v1/models?limit=1000");
}

#[tokio::test]
async fn api_keys_never_appear_in_debug_output() {
    let provider = connect("c", None, "sk-secret-value");
    assert!(!format!("{provider:?}").contains("sk-secret-value"));
}

/// Talks to the real API. Skipped unless explicitly requested with a key:
/// `ANTHROPIC_API_KEY=... cargo nextest run -p hame-llm --run-ignored only`
#[tokio::test]
#[ignore = "calls the real Anthropic API"]
async fn live_anthropic_round_trip() {
    let key = std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY");
    let adapter = connect("live", None, &key);
    let req = Request {
        model: "claude-haiku-5-5".into(),
        system: None,
        messages: vec![Message::user_text("Reply with the single word: ok")],
        tools: vec![],
        reasoning: Some("low".into()),
        max_tokens: 1_000,
        attachments: Default::default(),
        compact: None,
    };
    let mut stream = adapter.stream(&req).await.unwrap();
    let mut done = None;
    while let Some(item) = stream.next().await {
        if let Event::Done(c) = item.unwrap() {
            done = Some(c);
        }
    }
    assert_eq!(done.expect("a completion").stop, StopReason::EndTurn);
}

/// A deferred tool becomes callable once a tool result refers to it, the way ToolSearch
/// loads tools. Skipped unless requested with a key, like `live_anthropic_round_trip`.
#[tokio::test]
#[ignore = "calls the real Anthropic API"]
async fn live_a_tool_reference_loads_a_deferred_tool() {
    let key = std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY");
    let adapter = connect("live", None, &key);
    let search = ToolDef {
        name: "ToolSearch".into(),
        description: "Loads deferred tools by name: query \"select:<name>\".".into(),
        input_schema: json!({"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}),
        deferred: false,
    };
    let weather = ToolDef {
        deferred: true,
        ..weather_tool()
    };
    let messages = vec![
        Message::user_text("What's the weather in Paris? Use get_weather."),
        Message {
            role: Role::Assistant,
            content: vec![Block::ToolUse {
                id: "toolu_search".into(),
                name: "ToolSearch".into(),
                input: json!({"query": "select:get_weather"}),
                complete: true,
                raw: None,
            }],
        },
        Message {
            role: Role::User,
            content: vec![Block::ToolResult {
                tool_use_id: "toolu_search".into(),
                content: vec![Block::ToolReference {
                    name: "get_weather".into(),
                }],
                is_error: false,
            }],
        },
    ];
    let req = Request {
        model: "claude-haiku-5-5".into(),
        system: None,
        messages,
        tools: vec![search, weather],
        reasoning: Some("low".into()),
        max_tokens: 2_000,
        attachments: Default::default(),
        compact: None,
    };

    let mut stream = adapter.stream(&req).await.unwrap();
    let mut calls = Vec::new();
    while let Some(item) = stream.next().await {
        if let Event::BlockStop {
            block: Block::ToolUse { name, .. },
            ..
        } = item.unwrap()
        {
            calls.push(name);
        }
    }

    assert_eq!(calls, ["get_weather"]);
}

/// An on-demand compaction's response, shaped as the compaction docs describe it: the
/// block arrives whole in its start event, and the usage is in `iterations`.
fn compaction_stream() -> Vec<u8> {
    let events = [
        json!({"type": "message_start", "message": {"id": "msg_1", "model": "claude-opus-5-5", "usage": {"input_tokens": 0, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "compaction", "content": "<summary>Asked for the weather in Oslo.</summary>", "signature": "EuYB"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "compaction"}, "usage": {"input_tokens": 0, "output_tokens": 0, "iterations": [{"type": "compaction", "input_tokens": 144, "output_tokens": 276}]}}),
        json!({"type": "message_stop"}),
    ];

    events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect::<String>()
        .into_bytes()
}

/// A conversation compacted into `block`, then asked something new.
fn after_compaction(block: Block) -> Request {
    request(vec![Message {
        role: Role::User,
        content: vec![block, Block::text("And tomorrow?")],
    }])
}

#[tokio::test]
async fn a_compaction_block_keeps_its_signature_and_its_usage_counts_the_compaction() {
    let (events, error) = run_bytes(compaction_stream(), 7).await;

    assert!(error.is_none(), "{error:?}");
    let done = completion(&events);
    let Block::Compaction { summary, raw } = &done.message.content[0] else {
        panic!("expected a compaction, got {:?}", done.message.content);
    };
    assert_eq!(summary, "<summary>Asked for the weather in Oslo.</summary>");
    assert_eq!(raw.as_ref().unwrap().json["signature"], "EuYB");
    assert_eq!(
        (done.usage.input_tokens, done.usage.output_tokens),
        (144, 276)
    );
}

#[tokio::test]
async fn compaction_requests_and_requests_sending_a_block_back_carry_the_beta() {
    let (events, _) = run_bytes(compaction_stream(), 4096).await;
    let block = completion(&events).message.content[0].clone();
    let server = FakeServer::start(Reply::Sse {
        body: fixture("text"),
        chunk: 4096,
    })
    .await;
    let adapter = adapter(&server);
    let compact = Request {
        compact: Some("Keep the cities.".into()),
        ..request(vec![Message::user_text("hi")])
    };

    for request in [
        compact,
        after_compaction(block),
        request(vec![Message::user_text("hi")]),
    ] {
        let mut stream = adapter.stream(&request).await.unwrap();
        while stream.next().await.is_some() {}
    }

    let captured = server.requests();
    let beta = |i: usize| captured[i].headers.get("anthropic-beta").cloned();
    assert_eq!(beta(0).as_deref(), Some("compact-2026-09-04"));
    assert_eq!(beta(1).as_deref(), Some("compact-2026-09-04"));
    assert_eq!(beta(2), None);
    let body: Value = serde_json::from_str(&captured[0].body).unwrap();
    assert_eq!(
        body["compaction"],
        json!({"type": "summarize", "instructions": "Keep the cities."})
    );
    let body: Value = serde_json::from_str(&captured[1].body).unwrap();
    assert_eq!(body["messages"][0]["content"][0]["signature"], "EuYB");
}

#[tokio::test]
async fn a_compaction_from_another_account_is_sent_as_its_summary() {
    let (events, _) = run_bytes(compaction_stream(), 4096).await;
    let block = completion(&events).message.content[0].clone();

    let body = body(&after_compaction(block), "other-account");

    let first = &body["messages"][0]["content"][0];
    assert_eq!(first["type"], "text");
    assert!(
        first["text"]
            .as_str()
            .unwrap()
            .contains("Asked for the weather in Oslo.")
    );
}

/// The API takes back a compaction block as the first block of the first message, and the
/// summary carries what came before it. Skipped unless requested with a key, like
/// `live_anthropic_round_trip`.
#[tokio::test]
#[ignore = "calls the real Anthropic API"]
async fn live_a_compaction_block_is_accepted_back_and_carries_the_conversation() {
    let key = std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY");
    let adapter = connect("live", None, &key);
    let conversation = vec![
        Message::user_text("My project is called Bramblewick. Just say ok."),
        Message {
            role: Role::Assistant,
            content: vec![Block::text("ok")],
        },
    ];
    let compact = Request {
        model: "claude-haiku-5-5".into(),
        system: None,
        messages: conversation,
        tools: vec![],
        reasoning: Some("low".into()),
        max_tokens: 4_000,
        attachments: Default::default(),
        compact: Some("Summarize the conversation, keeping every name.".into()),
    };

    let done = collect(&*adapter, &compact).await;
    assert_eq!(
        done.stop,
        StopReason::Other {
            reason: "compaction".into()
        }
    );
    let block = done.message.content[0].clone();
    assert!(
        matches!(&block, Block::Compaction { raw: Some(_), .. }),
        "{block:?}"
    );
    let next = Request {
        messages: vec![Message {
            role: Role::User,
            content: vec![block, Block::text("What's my project called? One word.")],
        }],
        compact: None,
        ..compact
    };
    let done = collect(&*adapter, &next).await;

    assert_eq!(done.stop, StopReason::EndTurn);
    let text: String = done
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains("Bramblewick"), "{text}");
}

/// Streams a request to its completion.
async fn collect(adapter: &dyn Provider, request: &Request) -> Completion {
    let mut stream = adapter.stream(request).await.unwrap();
    let mut done = None;
    while let Some(item) = stream.next().await {
        if let Event::Done(c) = item.unwrap() {
            done = Some(c);
        }
    }

    done.expect("a completion")
}
