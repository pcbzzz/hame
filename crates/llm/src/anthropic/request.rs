//! Building the Messages API request body from a canonical [`Request`].

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hame_proto::conversation::Attachment;

use super::api::{
    Base64Source, BlockParam, CacheControl, ContentParam, MessageParam, MessagesRequest,
    OutputConfig, Role as ApiRole, Thinking, ThinkingDisplay, Tool,
};
use crate::catalog;
use crate::provider::{ErrorKind, LlmError};
use crate::types::{Block, Message, ProviderId, Request, Role};

/// The request body for a streaming Messages call. `credential` decides which stored
/// reasoning blocks can be sent back: they only work in the account that produced them.
pub fn body<'a>(request: &'a Request, credential: &str) -> Result<MessagesRequest<'a>, LlmError> {
    let effort = reasoning_level(request)?;
    let tools = request
        .tools
        .iter()
        .map(|tool| Tool {
            name: &tool.name,
            description: &tool.description,
            input_schema: &tool.input_schema,
            eager_input_streaming: true,
            defer_loading: tool.deferred,
        })
        .collect();
    let messages = request
        .messages
        .iter()
        .map(|m| message(m, request, credential))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();

    Ok(MessagesRequest {
        model: &request.model,
        max_tokens: request.max_tokens,
        stream: true,
        cache_control: CacheControl::Ephemeral,
        system: request.system.as_deref(),
        tools,
        thinking: Thinking::Adaptive {
            display: ThinkingDisplay::Summarized,
        },
        output_config: effort.map(|effort| OutputConfig { effort }),
        messages,
    })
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

/// A message, or `None` when nothing in it can be sent to Anthropic.
fn message(
    message: &Message,
    request: &Request,
    credential: &str,
) -> Result<Option<MessageParam>, LlmError> {
    let role = match message.role {
        Role::User => ApiRole::User,
        Role::Assistant => ApiRole::Assistant,
        Role::System => ApiRole::System,
    };
    let content = blocks(&message.content, request, credential)?;

    Ok((!content.is_empty()).then_some(MessageParam { role, content }))
}

fn blocks(
    blocks: &[Block],
    request: &Request,
    credential: &str,
) -> Result<Vec<ContentParam>, LlmError> {
    let content = blocks
        .iter()
        .map(|b| block(b, request, credential))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(content.into_iter().flatten().collect())
}

/// One content block. Blocks Anthropic produced are sent back as their raw JSON, unchanged.
fn block(
    block: &Block,
    request: &Request,
    credential: &str,
) -> Result<Option<ContentParam>, LlmError> {
    if let Some(raw) = block.raw()
        && raw.provider == ProviderId::Anthropic
    {
        // Thinking blocks only work in the account that produced them; elsewhere drop them.
        if matches!(block, Block::Reasoning { .. }) && raw.credential != credential {
            return Ok(None);
        }
        return Ok(Some(ContentParam::Replayed(raw.json.clone())));
    }

    let param = match block {
        Block::Text { text, .. } => BlockParam::Text { text: text.clone() },
        Block::Image { attachment } => BlockParam::Image {
            source: source(attachment, request)?,
        },
        Block::Document { attachment } => BlockParam::Document {
            source: source(attachment, request)?,
        },
        Block::ToolUse {
            id, name, input, ..
        } => BlockParam::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: input.clone(),
        },
        Block::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => BlockParam::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: blocks(content, request, credential)?,
            is_error: *is_error,
        },
        Block::ToolReference { name } => BlockParam::ToolReference {
            tool_name: name.clone(),
        },
        // Another provider's reasoning or unknown blocks mean nothing to Anthropic.
        Block::Reasoning { .. } | Block::Other { .. } => return Ok(None),
    };

    Ok(Some(ContentParam::Block(param)))
}

/// An attachment's bytes, from the request, as the base64 source Anthropic takes.
fn source(attachment: &Attachment, request: &Request) -> Result<Base64Source, LlmError> {
    let bytes = request.attachments.get(&attachment.hash).ok_or_else(|| {
        LlmError::new(
            ErrorKind::InvalidRequest,
            format!("the request lacks attachment {}", attachment.hash),
        )
    })?;

    Ok(Base64Source {
        media_type: attachment.media_type.clone(),
        data: STANDARD.encode(bytes),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::types::ToolDef;

    #[test]
    fn deferred_tools_tool_references_and_attachments() {
        let tool = |name: &str, deferred| ToolDef {
            name: name.into(),
            description: "d".into(),
            input_schema: json!({"type": "object"}),
            deferred,
        };
        let pdf = Attachment {
            hash: "ab12".into(),
            media_type: "application/pdf".into(),
            size: 5,
            dimensions: None,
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
                        Block::Document { attachment: pdf },
                    ],
                    is_error: false,
                }],
            }],
            tools: vec![tool("Now", false), tool("Later", true)],
            reasoning: None,
            max_tokens: 1000,
            attachments: [("ab12".to_string(), "%PDF-".into())].into(),
        };

        let body = serde_json::to_value(body(&request, "cred").unwrap()).unwrap();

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

    #[test]
    fn an_attachment_missing_from_the_request_is_refused() {
        let request = Request {
            model: "claude-opus-5-5".into(),
            system: None,
            messages: vec![Message {
                role: Role::User,
                content: vec![Block::Image {
                    attachment: Attachment {
                        hash: "ab12".into(),
                        media_type: "image/png".into(),
                        size: 5,
                        dimensions: Some((1, 1)),
                    },
                }],
            }],
            tools: vec![],
            reasoning: None,
            max_tokens: 1000,
            attachments: Default::default(),
        };

        let error = body(&request, "cred").unwrap_err();

        assert_eq!(error.kind, ErrorKind::InvalidRequest);
    }
}
