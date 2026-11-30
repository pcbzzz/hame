//! Building the Messages API request body from a canonical [`Request`].

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hame_proto::control::provider::ProviderType;
use hame_proto::conversation::{ApiFormat, Attachment, Block, Message, Role};

use super::api::{
    Base64Source, BlockParam, CacheControl, ContentParam, MessageParam, MessagesRequest,
    OutputConfig, Role as ApiRole, Thinking, ThinkingDisplay, Tool,
};
use crate::catalog;
use crate::provider::{ErrorKind, LlmError};
use crate::types::Request;

impl<'a> MessagesRequest<'a> {
    /// The request body for a streaming Messages call to `provider`, which decides which
    /// stored reasoning blocks can be sent back: they only work in the account that produced
    /// them.
    pub fn new(request: &'a Request, provider: &str) -> Result<Self, LlmError> {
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
            .filter_map(|m| MessageParam::new(m, request, provider).transpose())
            .collect::<Result<_, _>>()?;

        Ok(Self {
            model: &request.model,
            max_tokens: request.max_tokens,
            stream: true,
            cache_control: CacheControl::Ephemeral,
            system: request.system.as_deref(),
            tools,
            thinking: Thinking::Adaptive {
                display: ThinkingDisplay::Summarized,
            },
            output_config: OutputConfig::for_request(request)?,
            messages,
        })
    }
}

impl OutputConfig {
    /// The effort to send: the request's level if the model has it, else the model's
    /// default. Unknown models pass the level through unchecked.
    fn for_request(request: &Request) -> Result<Option<Self>, LlmError> {
        let model = catalog::find(ProviderType::Anthropic, &request.model);
        let effort = match (model, &request.reasoning) {
            (Some(model), Some(level)) if !model.reasoning_levels.contains(&level.as_str()) => {
                return Err(LlmError::new(
                    ErrorKind::InvalidRequest,
                    format!(
                        "{} has no reasoning level `{level}` (levels: {})",
                        model.id,
                        model.reasoning_levels.join(", ")
                    ),
                ));
            }
            (_, Some(level)) => Some(level.clone()),
            (Some(model), None) => Some(model.default_reasoning.to_string()),
            (None, None) => None,
        };

        Ok(effort.map(|effort| Self { effort }))
    }
}

impl MessageParam {
    /// A message, or `None` when nothing in it can be sent to Anthropic.
    fn new(message: &Message, request: &Request, provider: &str) -> Result<Option<Self>, LlmError> {
        let role = match message.role {
            Role::User => ApiRole::User,
            Role::Assistant => ApiRole::Assistant,
            Role::System => ApiRole::System,
        };
        let content = ContentParam::all(&message.content, request, provider)?;

        Ok((!content.is_empty()).then_some(Self { role, content }))
    }
}

impl ContentParam {
    /// The blocks that can be sent to Anthropic, in order.
    fn all(blocks: &[Block], request: &Request, provider: &str) -> Result<Vec<Self>, LlmError> {
        blocks
            .iter()
            .filter_map(|b| Self::new(b, request, provider).transpose())
            .collect()
    }

    /// One block, or `None` when it means nothing to Anthropic. Blocks Anthropic produced
    /// are sent back as their raw JSON, unchanged.
    fn new(block: &Block, request: &Request, provider: &str) -> Result<Option<Self>, LlmError> {
        if let Some(raw) = block.raw()
            && raw.api == ApiFormat::AnthropicMessages
        {
            // Thinking blocks only work in the account that produced them; elsewhere drop
            // them.
            if matches!(block, Block::Reasoning { .. }) && raw.provider != provider {
                return Ok(None);
            }
            return Ok(Some(Self::Replayed(raw.json.clone())));
        }

        let param = match block {
            Block::Text { text, .. } => BlockParam::Text { text: text.clone() },
            Block::Image { attachment } => BlockParam::Image {
                source: Base64Source::new(attachment, request)?,
            },
            Block::Document { attachment } => BlockParam::Document {
                source: Base64Source::new(attachment, request)?,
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
                content: Self::all(content, request, provider)?,
                is_error: *is_error,
            },
            Block::ToolReference { name } => BlockParam::ToolReference {
                tool_name: name.clone(),
            },
            // Another provider's reasoning or unknown blocks mean nothing to Anthropic.
            Block::Reasoning { .. } | Block::Other { .. } => return Ok(None),
        };

        Ok(Some(Self::Block(param)))
    }
}

impl Base64Source {
    /// An attachment's bytes, from the request.
    fn new(attachment: &Attachment, request: &Request) -> Result<Self, LlmError> {
        let bytes = request.attachments.get(&attachment.hash).ok_or_else(|| {
            LlmError::new(
                ErrorKind::InvalidRequest,
                format!("the request lacks attachment {}", attachment.hash),
            )
        })?;

        Ok(Self {
            media_type: attachment.media_type.clone(),
            data: STANDARD.encode(bytes),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use hame_proto::conversation::ToolDef;

    #[test]
    fn deferred_tools_tool_references_and_attachments_are_sent_in_the_api_shape() {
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

        let body = serde_json::to_value(MessagesRequest::new(&request, "cred").unwrap()).unwrap();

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

        let error = MessagesRequest::new(&request, "cred").unwrap_err();

        assert_eq!(error.kind, ErrorKind::InvalidRequest);
    }
}
