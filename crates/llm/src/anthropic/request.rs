//! Building the Messages API request body from a canonical [`Request`].

use serde_json::{Map, Value, json};

use crate::catalog;
use crate::provider::{ErrorKind, LlmError};
use crate::types::{Block, Message, ProviderId, Request, Role};

/// The request body for a streaming Messages call.
///
/// Deterministic: the same request always produces the same JSON (same key order), so a
/// growing conversation keeps an identical prefix and the prompt cache stays warm.
pub fn body(request: &Request, credential: &str) -> Result<Value, LlmError> {
    let effort = reasoning_level(request)?;
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("max_tokens".into(), json!(request.max_tokens));
    body.insert("stream".into(), json!(true));
    // Automatic prompt caching of the stable prefix.
    body.insert("cache_control".into(), json!({"type": "ephemeral"}));
    if let Some(system) = &request.system {
        body.insert("system".into(), json!(system));
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                let mut def = json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                    // Stream large inputs (file contents, code) as they're generated instead
                    // of in one burst at the end. The loop validates inputs before running.
                    "eager_input_streaming": true,
                });
                if tool.deferred {
                    // Kept out of the cached prefix until a tool_reference loads it.
                    def["defer_loading"] = json!(true);
                }
                def
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    // Adaptive thinking with readable summaries, so clients can show reasoning.
    body.insert(
        "thinking".into(),
        json!({"type": "adaptive", "display": "summarized"}),
    );
    if let Some(effort) = effort {
        body.insert("output_config".into(), json!({"effort": effort}));
    }
    let messages: Vec<Value> = request
        .messages
        .iter()
        .filter_map(|m| message(m, credential))
        .collect();
    body.insert("messages".into(), Value::Array(messages));
    Ok(Value::Object(body))
}

/// The effort to send: the request's level if the model has it, else the model's default.
/// Unknown models pass the level through unchecked.
fn reasoning_level(request: &Request) -> Result<Option<String>, LlmError> {
    match (catalog::find(&request.model), &request.reasoning) {
        (Some(model), Some(level)) if !model.reasoning_levels.contains(&level.as_str()) => {
            Err(LlmError::new(
                ErrorKind::InvalidRequest,
                format!(
                    "{} has no reasoning level `{level}` (levels: {})",
                    model.id,
                    model.reasoning_levels.join(", ")
                ),
            ))
        }
        (_, Some(level)) => Ok(Some(level.clone())),
        (Some(model), None) => Ok(Some(model.default_reasoning.to_string())),
        (None, None) => Ok(None),
    }
}

fn message(message: &Message, credential: &str) -> Option<Value> {
    let role = match message.role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::System => "system",
    };
    let content: Vec<Value> = message
        .content
        .iter()
        .filter_map(|b| block(b, credential))
        .collect();
    if content.is_empty() {
        return None;
    }
    Some(json!({"role": role, "content": content}))
}

/// One content block. Blocks Anthropic produced are sent back as their raw JSON, unchanged.
fn block(block: &Block, credential: &str) -> Option<Value> {
    if let Some(raw) = block.raw()
        && raw.provider == ProviderId::Anthropic
    {
        // Thinking blocks only work in the account that produced them; elsewhere drop them.
        if matches!(block, Block::Reasoning { .. }) && raw.credential != credential {
            return None;
        }
        return Some(raw.json.clone());
    }
    match block {
        Block::Text { text, .. } => Some(json!({"type": "text", "text": text})),
        Block::Image { media_type, data } => Some(json!({
            "type": "image",
            "source": {"type": "base64", "media_type": media_type, "data": data},
        })),
        Block::Document { media_type, data } => Some(json!({
            "type": "document",
            "source": {"type": "base64", "media_type": media_type, "data": data},
        })),
        Block::ToolUse {
            id, name, input, ..
        } => Some(json!({
            "type": "tool_use",
            "id": id,
            "name": name,
            "input": input,
        })),
        Block::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => {
            let content: Vec<Value> = content
                .iter()
                .filter_map(|b| self::block(b, credential))
                .collect();
            let mut result =
                json!({"type": "tool_result", "tool_use_id": tool_use_id, "content": content});
            if *is_error {
                result["is_error"] = json!(true);
            }
            Some(result)
        }
        Block::ToolReference { name } => Some(json!({"type": "tool_reference", "tool_name": name})),
        // Another provider's reasoning or unknown blocks mean nothing to Anthropic.
        Block::Reasoning { .. } | Block::Other { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ToolDef;

    #[test]
    fn deferred_tools_and_tool_references() {
        let tool = |name: &str, deferred| ToolDef {
            name: name.into(),
            description: "d".into(),
            input_schema: json!({"type": "object"}),
            deferred,
        };
        let request = Request {
            model: "claude-opus-5-5".into(),
            system: None,
            messages: vec![Message {
                role: Role::User,
                content: vec![Block::ToolResult {
                    tool_use_id: "t1".into(),
                    content: vec![
                        Block::ToolReference {
                            name: "Later".into(),
                        },
                        Block::Document {
                            media_type: "application/pdf".into(),
                            data: "JVBERi0=".into(),
                        },
                    ],
                    is_error: false,
                }],
            }],
            tools: vec![tool("Now", false), tool("Later", true)],
            reasoning: None,
            max_tokens: 1000,
        };
        let body = body(&request, "cred").unwrap();
        assert!(body["tools"][0].get("defer_loading").is_none());
        assert_eq!(body["tools"][1]["defer_loading"], json!(true));
        assert_eq!(
            body["messages"][0]["content"][0]["content"][0],
            json!({"type": "tool_reference", "tool_name": "Later"})
        );
        assert_eq!(
            body["messages"][0]["content"][0]["content"][1],
            json!({"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="}})
        );
    }
}
