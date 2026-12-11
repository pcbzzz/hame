//! Records real Anthropic streams as the adapter's test fixtures.
//!
//! Needs a key, and costs a few cents (short prompts, one web search):
//!
//! ```sh
//! ANTHROPIC_API_KEY=... cargo run -p hame-llm --example record
//! ```
//!
//! Writes the raw response bytes to `crates/llm/tests/fixtures/anthropic/<scenario>.sse`.
//! Pass scenario names to record only those. The adapter tests replay these files.
//!
//! Recording `thinking_tool` also records `followup`: the next turn of that conversation,
//! built by this crate from the recorded reply plus a tool result and sent to the real
//! API. Its request is saved as `followup.request.json`, so the tests can check that the
//! adapter still builds exactly the request the API accepted.

use std::path::{Path, PathBuf};

use hame_llm::Request;
use hame_llm::anthropic::{self, API_VERSION, DEFAULT_BASE_URL, api::MessagesRequest};
use hame_proto::conversation::{Block, Message, Role, ToolDef};
use serde_json::{Value, json};

/// The provider name recorded blocks are tagged with. Tests use the same name.
const PROVIDER: &str = "recording";

/// What the follow-up turn's tool result says.
pub const FOLLOWUP_TOOL_RESULT: &str = "18°C and sunny";

struct Scenario {
    name: &'static str,
    request: Request,
    /// Extra entries for `tools` that the canonical request can't express yet (server tools).
    extra_tools: Vec<Value>,
    /// Extra content blocks prepended to the first user message (e.g. a document).
    extra_content: Vec<Value>,
}

fn weather_tool() -> ToolDef {
    ToolDef {
        name: "get_weather".into(),
        description: "Current weather for a city.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {"city": {"type": "string"}},
            "required": ["city"],
            "additionalProperties": false,
        }),
        deferred: false,
    }
}

fn write_file_tool() -> ToolDef {
    ToolDef {
        name: "write_file".into(),
        description: "Write text to a file.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "content": {"type": "string"}},
            "required": ["path", "content"],
            "additionalProperties": false,
        }),
        deferred: false,
    }
}

fn req(
    model: &str,
    prompt: &str,
    tools: Vec<ToolDef>,
    reasoning: &str,
    max_tokens: u32,
) -> Request {
    Request {
        model: model.into(),
        system: Some("Be brief.".into()),
        messages: vec![Message::user_text(prompt)],
        tools,
        reasoning: Some(reasoning.into()),
        max_tokens,
        attachments: Default::default(),
        compact: None,
    }
}

fn scenario(name: &'static str, request: Request) -> Scenario {
    Scenario {
        name,
        request,
        extra_tools: vec![],
        extra_content: vec![],
    }
}

fn scenarios() -> Vec<Scenario> {
    vec![
        scenario(
            "text",
            req(
                "claude-haiku-5-5",
                "Say hello in five words.",
                vec![],
                "low",
                2_000,
            ),
        ),
        scenario(
            "thinking_tool",
            req(
                "claude-haiku-5-5",
                "I'm choosing between Paris and Oslo for a trip this week and want the warmer one. \
                 Think about which is likely warmer, then check that city with the tool.",
                vec![weather_tool()],
                "high",
                8_000,
            ),
        ),
        scenario(
            "parallel_tools",
            req(
                "claude-haiku-5-5",
                "Get the current weather for Paris, Oslo and Cairo. Call the tool for all three \
                 cities at once, in parallel, before saying anything else.",
                vec![weather_tool()],
                "low",
                2_000,
            ),
        ),
        scenario(
            "max_tokens_tool",
            req(
                "claude-haiku-5-5",
                "Write a 400-word poem about rust and save it to poem.txt with write_file. \
                 Call the tool immediately.",
                vec![write_file_tool()],
                "low",
                120,
            ),
        ),
        Scenario {
            extra_content: vec![json!({
                "type": "document",
                "source": {
                    "type": "text",
                    "media_type": "text/plain",
                    "data": "The hame daemon stores sessions in SQLite. \
                             Each session is an append-only event log. \
                             Clients subscribe from a cursor and receive history, then live events.",
                },
                "title": "Hame notes",
                "citations": {"enabled": true},
            })],
            ..scenario(
                "citations",
                req(
                    "claude-haiku-5-5",
                    "Using the document, where are sessions stored and how? Cite the document.",
                    vec![],
                    "low",
                    2_000,
                ),
            )
        },
        Scenario {
            extra_tools: vec![
                // Haiku has the version without dynamic filtering.
                json!({"type": "web_search_20250305", "name": "web_search", "max_uses": 1}),
            ],
            ..scenario(
                "web_search",
                req(
                    "claude-haiku-5-5",
                    "Search the web once for when Rust 1.0 was released, then answer in one sentence.",
                    vec![],
                    "low",
                    4_000,
                ),
            )
        },
    ]
}

fn body_for(scenario: &Scenario) -> Result<Value, Box<dyn std::error::Error>> {
    let mut body = serde_json::to_value(MessagesRequest::new(&scenario.request, PROVIDER)?)?;
    let object = body
        .as_object_mut()
        .ok_or("request body is not an object")?;
    if !scenario.extra_tools.is_empty()
        && let Value::Array(tools) = object.entry("tools").or_insert_with(|| json!([]))
    {
        tools.extend(scenario.extra_tools.iter().cloned());
    }
    if !scenario.extra_content.is_empty()
        && let Some(Value::Array(content)) = object
            .get_mut("messages")
            .and_then(|m| m.get_mut(0))
            .and_then(|m| m.get_mut("content"))
    {
        for (i, block) in scenario.extra_content.iter().enumerate() {
            content.insert(i, block.clone());
        }
    }
    Ok(body)
}

/// The next turn of the `thinking_tool` conversation: the recorded reply sent back as this
/// crate replays it, plus a tool result.
async fn followup_request(
    thinking_tool: &Scenario,
    recorded: &[u8],
) -> Result<Request, Box<dyn std::error::Error>> {
    let reply = anthropic::assemble(recorded, &thinking_tool.request.model, PROVIDER).await?;
    let tool_id = reply
        .message
        .content
        .iter()
        .find_map(|b| match b {
            Block::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .ok_or("the thinking_tool recording has no tool call; record it again")?;
    let mut followup = thinking_tool.request.clone();
    followup.messages.push(reply.message);
    followup.messages.push(Message {
        role: Role::User,
        content: vec![Block::ToolResult {
            tool_use_id: tool_id,
            content: vec![Block::text(FOLLOWUP_TOOL_RESULT)],
            is_error: false,
        }],
    });

    Ok(followup)
}

async fn send(
    client: &reqwest::Client,
    key: &str,
    name: &str,
    body: &Value,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let response = client
        .post(format!("{DEFAULT_BASE_URL}/v1/messages"))
        .header("x-api-key", key)
        .header("anthropic-version", API_VERSION)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await?;
    let status = response.status();
    let bytes = response.bytes().await?;
    if !status.is_success() {
        return Err(format!("{name}: HTTP {status}: {}", String::from_utf8_lossy(&bytes)).into());
    }
    Ok(bytes.to_vec())
}

fn save(out: &Path, file: &str, bytes: &[u8]) -> std::io::Result<()> {
    let path = out.join(file);
    std::fs::write(&path, bytes)?;
    println!("wrote {} ({} bytes)", path.display(), bytes.len());
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = std::env::var("ANTHROPIC_API_KEY").map_err(|_| "set ANTHROPIC_API_KEY")?;
    let only: Vec<String> = std::env::args().skip(1).collect();
    let wanted = |name: &str| only.is_empty() || only.iter().any(|n| n == name);
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/anthropic");
    std::fs::create_dir_all(&out)?;
    let client = reqwest::Client::new();

    for scenario in scenarios() {
        // The follow-up depends on thinking_tool, so recording either records both.
        let with_followup = scenario.name == "thinking_tool" && wanted("followup");
        if !wanted(scenario.name) && !with_followup {
            continue;
        }
        let bytes = send(&client, &key, scenario.name, &body_for(&scenario)?).await?;
        save(&out, &format!("{}.sse", scenario.name), &bytes)?;

        if scenario.name == "thinking_tool" {
            let followup = followup_request(&scenario, &bytes).await?;
            let body = serde_json::to_value(MessagesRequest::new(&followup, PROVIDER)?)?;
            let response = send(&client, &key, "followup", &body).await?;
            save(
                &out,
                "followup.request.json",
                serde_json::to_string_pretty(&body)?.as_bytes(),
            )?;
            save(&out, "followup.sse", &response)?;
        }
    }
    Ok(())
}
