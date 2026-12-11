//! The OpenAI adapter over HTTP, against a local fake server: real streams recorded with
//! `examples/record_openai.rs` (in `tests/fixtures/openai/`), and bodies built from the
//! documented event shapes for what can't be recorded on demand.

mod support;

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::StreamExt;
use hame_llm::openai::{self, api::ResponsesRequest};
use hame_llm::{Completion, Connector, ErrorKind, Event, LlmError, Provider, Request};
use hame_proto::control::provider::{ProviderInfo, ProviderType, Secret};
use hame_proto::conversation::{Block, Message, Role, StopReason};
use serde_json::{Value, json};
use support::{FakeServer, Reply};

fn connect(server: &FakeServer) -> Arc<dyn Provider> {
    let provider = ProviderInfo {
        name: "openai".into(),
        provider_type: ProviderType::OpenAi,
        url: Some(server.base_url.clone()),
        hint: None,
        added_at: 0,
    };

    Connector::new()
        .unwrap()
        .connect(&provider, Some(&Secret::new("sk-test")))
        .unwrap()
}

fn request() -> Request {
    Request {
        model: "gpt-6.2-astra".into(),
        system: Some("Be brief.".into()),
        messages: vec![Message::user_text("hi")],
        tools: vec![],
        reasoning: Some("high".into()),
        max_tokens: 8000,
        attachments: Default::default(),
        compact: None,
    }
}

/// An SSE body carrying `events`, each as its own `event:`/`data:` pair.
fn sse(events: &[Value]) -> Vec<u8> {
    events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect::<String>()
        .into_bytes()
}

/// The request path, key, stateless flags and a streamed reply, end to end.
#[tokio::test]
async fn a_streamed_reply_arrives_from_a_stateless_request() {
    let message = json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                         "content": [{"type": "output_text", "text": "Hello", "annotations": []}]});
    let body = sse(&[
        json!({"type": "response.created", "sequence_number": 0,
               "response": {"id": "resp_1", "model": "gpt-6.2-astra", "status": "in_progress"}}),
        json!({"type": "response.output_item.added", "output_index": 0, "sequence_number": 1,
               "item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "in_progress", "content": []}}),
        json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
               "content_index": 0, "delta": "Hello", "logprobs": [], "sequence_number": 2}),
        json!({"type": "response.output_item.done", "output_index": 0, "sequence_number": 3, "item": message}),
        json!({"type": "response.completed", "sequence_number": 4,
               "response": {"id": "resp_1", "status": "completed",
                            "usage": {"input_tokens": 12, "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
                                      "output_tokens": 3, "output_tokens_details": {"reasoning_tokens": 0},
                                      "total_tokens": 15}}}),
    ]);
    let server = FakeServer::start(Reply::Sse { body, chunk: 7 }).await;

    let mut stream = connect(&server).stream(&request()).await.unwrap();
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.unwrap());
    }

    let captured = &server.requests()[0];
    assert_eq!(captured.path, "/v1/responses");
    assert_eq!(captured.headers["authorization"], "Bearer sk-test");
    let sent: Value = serde_json::from_str(&captured.body).unwrap();
    assert_eq!(
        sent["store"], false,
        "history is sent each time, never stored"
    );
    assert_eq!(sent["stream"], true);
    assert_eq!(
        sent["reasoning"],
        json!({"effort": "high", "summary": "auto"})
    );
    assert_eq!(sent["max_output_tokens"], 8000);
    match events.last() {
        Some(Event::Done(done)) => {
            assert_eq!(done.stop, StopReason::EndTurn);
            assert!(
                matches!(&done.message.content[..], [Block::Text { text, .. }] if text == "Hello")
            );
        }
        other => panic!("expected Done, got {other:?}"),
    }
}

async fn http_error(code: u16, body: Value) -> LlmError {
    let server = FakeServer::start(Reply::Status {
        code,
        headers: vec![("retry-after", "3".into())],
        body: body.to_string(),
    })
    .await;

    match connect(&server).stream(&request()).await {
        Ok(_) => panic!("expected an HTTP error"),
        Err(error) => error,
    }
}

/// Quota errors are 429s like rate limits, but waiting won't fix them.
#[tokio::test]
async fn quota_errors_are_not_retried_but_rate_limits_are() {
    let quota = http_error(
        429,
        json!({"error": {"message": "out of credits", "type": "insufficient_quota",
                                                 "param": null, "code": "insufficient_quota"}}),
    )
    .await;
    let limited = http_error(
        429,
        json!({"error": {"message": "slow down", "type": "rate_limit_error",
                                                   "param": null, "code": "rate_limit_exceeded"}}),
    )
    .await;

    assert_eq!(quota.kind, ErrorKind::SpendCap);
    assert!(!quota.retryable());
    assert_eq!(limited.kind, ErrorKind::RateLimited);
    assert_eq!(limited.retry_after, Some(std::time::Duration::from_secs(3)));
}

#[tokio::test]
async fn the_model_list_gives_ids_without_limits() {
    let server = FakeServer::start(Reply::Status {
        code: 200,
        headers: vec![],
        body: json!({"object": "list", "data": [
            {"id": "gpt-6.2-astra", "object": "model", "created": 1764000000, "owned_by": "openai"},
        ]})
        .to_string(),
    })
    .await;

    let models = connect(&server).models().await.unwrap();

    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "gpt-6.2-astra");
    assert_eq!(models[0].max_output_tokens, None);
    assert_eq!(
        server.requests()[0].headers["authorization"],
        "Bearer sk-test"
    );
}

/// The provider name the recorder tags blocks with.
const RECORDED_PROVIDER: &str = "recording";

fn fixture(name: &str, extension: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/openai")
        .join(format!("{name}.{extension}"));
    std::fs::read(&path).unwrap_or_else(|_| {
        panic!(
            "missing recording {}; record it with \
             `OPENAI_API_KEY=... cargo run -p hame-llm --example record_openai {name}`",
            path.display()
        )
    })
}

/// Streams a recording through the adapter, `chunk` bytes at a time.
async fn replay(name: &str, chunk: usize) -> Vec<Event> {
    let server = FakeServer::start(Reply::Sse {
        body: fixture(name, "sse"),
        chunk,
    })
    .await;
    let mut stream = connect(&server).stream(&request()).await.unwrap();
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.unwrap());
    }

    events
}

fn completion(events: &[Event]) -> &Completion {
    match events.last() {
        Some(Event::Done(done)) => done,
        other => panic!("expected Done last, got {other:?}"),
    }
}

/// Every real stream assembles into one finished response, however it's split up.
#[tokio::test]
async fn every_recording_assembles_whatever_its_chunking() {
    for name in [
        "text",
        "reasoning_tool",
        "followup",
        "document",
        "max_tokens",
        "caching",
    ] {
        let whole = replay(name, 64 * 1024).await;
        let dribbled = replay(name, 7).await;

        assert_eq!(completion(&whole), completion(&dribbled), "{name}");
    }
}

#[tokio::test]
async fn a_recorded_text_reply_is_exactly_its_deltas() {
    let events = replay("text", 64).await;

    let deltas: String = events
        .iter()
        .filter_map(|e| match e {
            Event::TextDelta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let done = completion(&events);
    assert_eq!(done.stop, StopReason::EndTurn);
    assert!(matches!(&done.message.content[..], [Block::Text { text, .. }] if *text == deltas));
}

#[tokio::test]
async fn a_recorded_tool_call_is_runnable() {
    let events = replay("reasoning_tool", 64).await;

    let done = completion(&events);
    assert_eq!(done.stop, StopReason::ToolUse);
    let call = done
        .message
        .content
        .iter()
        .find_map(|b| match b {
            Block::ToolUse {
                name,
                input,
                complete,
                ..
            } => Some((name, input, complete)),
            _ => None,
        })
        .expect("a tool call");
    assert_eq!(call.0, "get_weather");
    assert!(call.1["city"].is_string(), "{}", call.1);
    assert!(call.2);
}

#[tokio::test]
async fn a_recorded_reply_cut_off_by_the_output_limit_says_so() {
    let events = replay("max_tokens", 64).await;

    assert_eq!(completion(&events).stop, StopReason::MaxTokens);
}

/// A reply that read its prompt from the cache: OpenAI's input count includes the cached
/// tokens, and hame's doesn't, so they must be counted once.
#[tokio::test]
async fn a_recorded_cache_hit_counts_cached_input_once() {
    let body = fixture("caching", "sse");
    let reported = String::from_utf8(body)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str::<Value>(data).unwrap())
        .find(|event| event["type"] == "response.completed")
        .unwrap()["response"]["usage"]
        .clone();

    let usage = completion(&replay("caching", 64 * 1024).await).usage;

    assert!(usage.cache_read_tokens > 0, "{reported}");
    assert_eq!(
        usage.cache_read_tokens,
        reported["input_tokens_details"]["cached_tokens"]
    );
    assert_eq!(
        usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens,
        reported["input_tokens"]
    );
}

/// The recorder built the next turn of `reasoning_tool` with this crate, and the real API
/// accepted it. The adapter must still send the recorded reply back exactly that way.
#[tokio::test]
async fn the_adapter_still_replays_the_reply_the_real_api_accepted() {
    let accepted: Value = serde_json::from_slice(&fixture("followup.request", "json")).unwrap();
    let replayed_reasoning = accepted["input"].as_array().unwrap().iter().any(|item| {
        item["type"] == "reasoning"
            && item["encrypted_content"]
                .as_str()
                .is_some_and(|c| !c.is_empty())
    });
    assert!(
        replayed_reasoning,
        "the accepted request replayed a reasoning item; re-record reasoning_tool if the model \
         skipped reasoning"
    );
    let reply = openai::assemble(
        &fixture("reasoning_tool", "sse"),
        "gpt-6.2-astra",
        RECORDED_PROVIDER,
    )
    .await
    .unwrap();
    // The recorder answers every call with the same result.
    let result = accepted["input"].as_array().unwrap().last().unwrap()["output"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    let results = reply
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::ToolUse { id, .. } => Some(Block::ToolResult {
                tool_use_id: id.clone(),
                content: vec![Block::text(result.clone())],
                is_error: false,
            }),
            _ => None,
        })
        .collect();
    let mut history = request();
    history.messages.push(reply.message);
    history.messages.push(Message {
        role: Role::User,
        content: results,
    });

    let rebuilt =
        serde_json::to_value(ResponsesRequest::new(&history, RECORDED_PROVIDER).unwrap()).unwrap();

    // Past the system prompt and the opening user message, which this test doesn't rebuild.
    let tail = |body: &Value| body["input"].as_array().unwrap()[2..].to_vec();
    assert_eq!(
        tail(&rebuilt),
        tail(&accepted),
        "the adapter no longer replays the reply the way the API accepted it \
         (if reasoning_tool was re-recorded alone, record it again: followup is recorded with it)"
    );
}
