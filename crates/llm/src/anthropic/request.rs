//! Building the Messages API request body from a canonical [`Request`].

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hame_proto::conversation::{ApiFormat, Attachment, Block, Message, Role};

use super::api::{
    Base64Source, BlockParam, CacheControl, Compaction, ContentParam, MessageParam,
    MessagesRequest, OutputConfig, Role as ApiRole, Thinking, ThinkingDisplay, Tool,
};
use crate::provider::{ErrorKind, LlmError};
use crate::types::Request;
use crate::types::compaction_text;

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
            // No level chosen: the model's own default applies.
            output_config: request
                .reasoning
                .clone()
                .map(|effort| OutputConfig { effort }),
            compaction: request
                .compact
                .as_deref()
                .map(|instructions| Compaction::Summarize { instructions }),
            messages,
        })
    }

    /// Whether the request needs the compaction beta: it asks for a compaction or sends
    /// one back.
    pub fn uses_compaction(&self) -> bool {
        self.compaction.is_some()
            || self
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .any(|c| matches!(c, ContentParam::Replayed(json) if json["type"] == "compaction"))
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
            // Thinking and compaction blocks are signed for the account that produced them;
            // elsewhere thinking is dropped and a compaction's summary sent as text.
            match block {
                Block::Reasoning { .. } if raw.provider != provider => return Ok(None),
                Block::Compaction { .. } if raw.provider != provider => {}
                _ => return Ok(Some(Self::Replayed(raw.json.clone()))),
            }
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
            Block::Compaction { summary, .. } => BlockParam::Text {
                text: compaction_text(summary),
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
            compact: None,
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
            compact: None,
        };

        let error = MessagesRequest::new(&request, "cred").unwrap_err();

        assert_eq!(error.kind, ErrorKind::InvalidRequest);
    }

    /// A conversation can move from OpenAI to Anthropic: text and tool calls carry over in
    /// Anthropic's shape, and OpenAI's reasoning, meaningless to Anthropic, is left out.
    #[test]
    fn an_openai_reply_is_rewritten_and_its_reasoning_left_out() {
        let raw = |json: serde_json::Value| hame_proto::conversation::Raw {
            api: ApiFormat::OpenAiResponses,
            provider: "openai".into(),
            model: "gpt-6.2-astra".into(),
            json,
        };
        let request = Request {
            model: "claude-opus-5-5".into(),
            system: None,
            messages: vec![Message {
                role: Role::Assistant,
                content: vec![
                    Block::Reasoning {
                        summary: None,
                        raw: raw(json!({"type": "reasoning", "encrypted_content": "x"})),
                    },
                    Block::Text {
                        text: "Checking.".into(),
                        raw: Some(raw(json!({"type": "message"}))),
                    },
                    Block::ToolUse {
                        id: "call_1".into(),
                        name: "get_weather".into(),
                        input: json!({"city": "Oslo"}),
                        complete: true,
                        raw: Some(raw(json!({"type": "function_call"}))),
                    },
                ],
            }],
            tools: vec![],
            reasoning: None,
            max_tokens: 1000,
            attachments: Default::default(),
            compact: None,
        };

        let body =
            serde_json::to_value(MessagesRequest::new(&request, "anthropic").unwrap()).unwrap();

        assert_eq!(
            body["messages"][0]["content"],
            json!([
                {"type": "text", "text": "Checking."},
                {"type": "tool_use", "id": "call_1", "name": "get_weather", "input": {"city": "Oslo"}},
            ])
        );
    }
}
