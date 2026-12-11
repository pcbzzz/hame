//! Records real OpenAI Responses streams as the adapter's test fixtures.
//!
//! Needs a key, and costs a few cents (short prompts):
//!
//! ```sh
//! OPENAI_API_KEY=... cargo run -p hame-llm --example record_openai
//! ```
//!
//! Writes the raw response bytes to `crates/llm/tests/fixtures/openai/<scenario>.sse`.
//! Pass scenario names to record only those.
//!
//! Recording `reasoning_tool` also records `followup`: the next turn of that conversation,
//! built by this crate from the recorded reply (reasoning items included) plus a tool result
//! and sent to the real API. Its request is saved as `followup.request.json`, so the tests
//! can check the adapter still builds exactly the request the API accepted.
//!
//! Recording `caching` sends a system prompt long enough to be cached (over 1,024 tokens)
//! twice and saves the second reply, whose usage reads from the cache. Naming
//! `compare_instructions` sends the same prompt in top-level `instructions` instead and
//! prints both runs' cached tokens; it saves nothing and only runs when named.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use hame_llm::Request;
use hame_llm::openai::{self, DEFAULT_BASE_URL, api::ResponsesRequest};
use hame_proto::conversation::{Attachment, Block, Message, Role, ToolDef};
use serde_json::{Value, json};

/// The provider name recorded blocks are tagged with. Tests use the same name.
const PROVIDER: &str = "recording";

/// The model recorded: the small one, since recordings check structure, not wording.
const MODEL: &str = "gpt-5.6-luna";

/// What the follow-up turn's tool result says.
const FOLLOWUP_TOOL_RESULT: &str = "18°C and sunny";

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

fn request(prompt: Vec<Block>, tools: Vec<ToolDef>, reasoning: &str, max_tokens: u32) -> Request {
    Request {
        model: MODEL.into(),
        system: Some("Be brief.".into()),
        messages: vec![Message {
            role: Role::User,
            content: prompt,
        }],
        tools,
        reasoning: Some(reasoning.into()),
        max_tokens,
        attachments: Default::default(),
        compact: None,
    }
}

/// A one-page PDF saying `text`, with a correct cross-reference table.
fn tiny_pdf(text: &str) -> Vec<u8> {
    let stream = format!("BT /F1 18 Tf 72 720 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];

    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", i + 1).bytes());
    }
    let xref = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    pdf.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );

    pdf
}

fn scenarios() -> Vec<(&'static str, Request)> {
    let pdf = tiny_pdf("The project is called hame.");
    let attachment = Attachment {
        hash: "pdf".into(),
        media_type: "application/pdf".into(),
        size: pdf.len() as u64,
        dimensions: None,
    };
    let mut document = request(
        vec![
            Block::Document { attachment },
            Block::text("What is the project called, per this document?"),
        ],
        vec![],
        "low",
        2_000,
    );
    document.attachments = [("pdf".to_string(), Bytes::from(pdf))].into();

    vec![
        (
            "text",
            request(
                vec![Block::text("Say hello in five words.")],
                vec![],
                "low",
                2_000,
            ),
        ),
        (
            "reasoning_tool",
            request(
                vec![Block::text(
                    "I'm planning a trip this week and want somewhere warm but not hot. \
                     The candidates are Reykjavik, Lisbon, Cairo and Oslo. Reason about \
                     which one best fits, given typical late-November weather, then check \
                     only that city with the tool.",
                )],
                vec![weather_tool()],
                "high",
                8_000,
            ),
        ),
        ("document", document),
        (
            "max_tokens",
            request(
                vec![Block::text("Write a 500-word story about a lighthouse.")],
                vec![],
                "low",
                64,
            ),
        ),
    ]
}

/// The next turn of `reasoning_tool`: the recorded reply sent back as this crate replays
/// it, plus a tool result.
async fn followup_request(
    first: &Request,
    recorded: &[u8],
) -> Result<Request, Box<dyn std::error::Error>> {
    let reply = openai::assemble(recorded, MODEL, PROVIDER).await?;
    // Every call needs its result.
    let results: Vec<Block> = reply
        .message
        .content
        .iter()
        .filter_map(|b| match b {
            Block::ToolUse { id, .. } => Some(Block::ToolResult {
                tool_use_id: id.clone(),
                content: vec![Block::text(FOLLOWUP_TOOL_RESULT)],
                is_error: false,
            }),
            _ => None,
        })
        .collect();
    if results.is_empty() {
        return Err("the reasoning_tool recording has no tool call; record it again".into());
    }
    let mut followup = first.clone();
    followup.messages.push(reply.message);
    followup.messages.push(Message {
        role: Role::User,
        content: results,
    });

    Ok(followup)
}

/// A system prompt of about 2,500 tokens, starting with `nonce` so earlier runs can't have
/// cached it.
fn long_system_prompt(nonce: u128) -> String {
    let rules: String = (1..=120)
        .map(|n| {
            format!(
                "Rule {n}: when a question concerns topic number {n}, answer in at most {n} \
                 words and mention the number {n} once.\n"
            )
        })
        .collect();

    format!("Run {nonce}. Be brief, and follow these rules.\n{rules}")
}

/// Sends `body` twice and returns the second reply, after checking it read from the cache.
async fn send_twice(
    client: &reqwest::Client,
    key: &str,
    name: &str,
    body: &Value,
) -> Result<(u64, Vec<u8>), Box<dyn std::error::Error>> {
    send(client, key, name, body).await?;
    let second = send(client, key, name, body).await?;
    let cached = openai::assemble(&second, MODEL, PROVIDER)
        .await?
        .usage
        .cache_read_tokens;

    Ok((cached, second))
}

/// Records `caching`, and with `compare` also measures the same prompt sent in
/// `instructions`.
async fn record_caching(
    client: &reqwest::Client,
    key: &str,
    out: &Path,
    record: bool,
    compare: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let mut request = request(
        vec![Block::text("What does rule 7 say?")],
        vec![],
        "low",
        2_000,
    );

    if record {
        request.system = Some(long_system_prompt(nonce));
        let body = serde_json::to_value(ResponsesRequest::new(&request, PROVIDER)?)?;
        let (cached, bytes) = send_twice(client, key, "caching", &body).await?;
        println!("developer message: {cached} cached input tokens on the second request");
        if cached == 0 {
            return Err("the second request read nothing from the cache; record it again".into());
        }
        save(out, "caching.sse", &bytes)?;
    }

    if compare {
        // A different nonce, so this prompt starts uncached too.
        let system = long_system_prompt(nonce + 1);
        request.system = None;
        let mut body = serde_json::to_value(ResponsesRequest::new(&request, PROVIDER)?)?;
        body["instructions"] = Value::String(system);
        let (cached, _) = send_twice(client, key, "compare_instructions", &body).await?;
        println!("instructions: {cached} cached input tokens on the second request");
    }

    Ok(())
}

async fn send(
    client: &reqwest::Client,
    key: &str,
    name: &str,
    body: &Value,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let response = client
        .post(format!("{DEFAULT_BASE_URL}/v1/responses"))
        .bearer_auth(key)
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
    let key = std::env::var("OPENAI_API_KEY").map_err(|_| "set OPENAI_API_KEY")?;
    let only: Vec<String> = std::env::args().skip(1).collect();
    let wanted = |name: &str| only.is_empty() || only.iter().any(|n| n == name);
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/openai");
    std::fs::create_dir_all(&out)?;
    let client = reqwest::Client::new();

    let compare = only.iter().any(|n| n == "compare_instructions");
    if wanted("caching") || compare {
        record_caching(&client, &key, &out, wanted("caching"), compare).await?;
    }

    for (name, request) in scenarios() {
        // The follow-up depends on reasoning_tool, so recording either records both.
        let with_followup = name == "reasoning_tool" && wanted("followup");
        if !wanted(name) && !with_followup {
            continue;
        }
        let body = serde_json::to_value(ResponsesRequest::new(&request, PROVIDER)?)?;
        let bytes = send(&client, &key, name, &body).await?;
        save(&out, &format!("{name}.sse"), &bytes)?;

        if name == "reasoning_tool" {
            let followup = followup_request(&request, &bytes).await?;
            let body = serde_json::to_value(ResponsesRequest::new(&followup, PROVIDER)?)?;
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
