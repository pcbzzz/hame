//! Building the Responses request body from a canonical [`Request`].

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hame_proto::conversation::{ApiFormat, Attachment, Block, Message, Role};

use super::api::{
    ContentPart, Detail, FunctionTool, InputItem, ItemParam, MessageContent, Reasoning,
    ReasoningSummary, ResponsesRequest, Role as ApiRole,
};
use crate::provider::{ErrorKind, LlmError};
use crate::types::{Request, compaction_text};

impl<'a> ResponsesRequest<'a> {
    /// The request body for a streaming, stateless call to `provider`, which decides which
    /// stored reasoning items can be sent back: they only work for the account that produced
    /// them.
    pub fn new(request: &'a Request, provider: &str) -> Result<Self, LlmError> {
        let tools = request
            .tools
            .iter()
            .map(|tool| FunctionTool {
                name: &tool.name,
                description: &tool.description,
                parameters: &tool.input_schema,
                strict: false,
            })
            .collect();
        let mut input: Vec<_> = request
            .system
            .iter()
            .map(|system| {
                InputItem::Item(ItemParam::Message {
                    role: ApiRole::Developer,
                    content: MessageContent::Text(system.clone()),
                })
            })
            .collect();
        for message in &request.messages {
            InputItem::push_message(&mut input, message, request, provider)?;
        }

        Ok(Self {
            model: &request.model,
            stream: true,
            store: false,
            input,
            tools,
            reasoning: Reasoning {
                effort: request.reasoning.clone(),
                summary: ReasoningSummary::Auto,
            },
            max_output_tokens: request.max_tokens,
        })
    }
}

impl InputItem {
    /// Adds a message's items. A user message's tool results become their own items, in
    /// place; its other content becomes message items around them.
    fn push_message(
        input: &mut Vec<Self>,
        message: &Message,
        request: &Request,
        provider: &str,
    ) -> Result<(), LlmError> {
        match message.role {
            Role::User | Role::System => {
                let role = match message.role {
                    Role::System => ApiRole::Developer,
                    _ => ApiRole::User,
                };
                let mut parts = Vec::new();
                for block in &message.content {
                    match block {
                        Block::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => {
                            Self::flush(input, role, &mut parts);
                            input.push(Self::Item(ItemParam::FunctionCallOutput {
                                call_id: tool_use_id.clone(),
                                output: ContentPart::all(content, request)?,
                            }));
                        }
                        block => parts.extend(ContentPart::new(block, request)?),
                    }
                }
                Self::flush(input, role, &mut parts);
            }
            Role::Assistant => {
                for block in &message.content {
                    input.extend(Self::from_reply(block, provider));
                }
            }
        }

        Ok(())
    }

    /// One block of an earlier reply. Items OpenAI produced go back as their raw JSON,
    /// unchanged; another format's text and tool calls are rewritten; anything else means
    /// nothing to OpenAI.
    fn from_reply(block: &Block, provider: &str) -> Option<Self> {
        if let Some(raw) = block.raw()
            && raw.api == ApiFormat::OpenAiResponses
        {
            // Reasoning items only work for the account that produced them.
            if matches!(block, Block::Reasoning { .. }) && raw.provider != provider {
                return None;
            }
            return Some(Self::Replayed(raw.json.clone()));
        }

        match block {
            Block::Text { text, .. } => Some(Self::Item(ItemParam::Message {
                role: ApiRole::Assistant,
                content: MessageContent::Text(text.clone()),
            })),
            Block::ToolUse {
                id, name, input, ..
            } => Some(Self::Item(ItemParam::FunctionCall {
                call_id: id.clone(),
                name: name.clone(),
                arguments: input.to_string(),
            })),
            _ => None,
        }
    }

    /// Ends the message being gathered, if it has content.
    fn flush(input: &mut Vec<Self>, role: ApiRole, parts: &mut Vec<ContentPart>) {
        if !parts.is_empty() {
            input.push(Self::Item(ItemParam::Message {
                role,
                content: MessageContent::Parts(std::mem::take(parts)),
            }));
        }
    }
}

impl ContentPart {
    /// The parts that can be sent to OpenAI, in order.
    fn all(blocks: &[Block], request: &Request) -> Result<Vec<Self>, LlmError> {
        let parts = blocks
            .iter()
            .map(|b| Self::new(b, request))
            .collect::<Result<Vec<_>, _>>()?;

        Ok(parts.into_iter().flatten().collect())
    }

    /// One block of input, or `None` when it means nothing to OpenAI (a tool reference,
    /// another format's reasoning).
    fn new(block: &Block, request: &Request) -> Result<Option<Self>, LlmError> {
        let part = match block {
            Block::Text { text, .. } => Self::InputText { text: text.clone() },
            Block::Compaction { summary, .. } => Self::InputText {
                text: compaction_text(summary),
            },
            Block::Image { attachment } => Self::InputImage {
                image_url: data_url(attachment, request)?,
                detail: Detail::Auto,
            },
            Block::Document { attachment } => Self::InputFile {
                filename: format!(
                    "document.{}",
                    attachment.media_type.rsplit('/').next().unwrap_or("bin")
                ),
                file_data: data_url(attachment, request)?,
            },
            _ => return Ok(None),
        };

        Ok(Some(part))
    }
}

/// An attachment's bytes, from the request, as a base64 data URL.
fn data_url(attachment: &Attachment, request: &Request) -> Result<String, LlmError> {
    let bytes = request.attachments.get(&attachment.hash).ok_or_else(|| {
        LlmError::new(
            ErrorKind::InvalidRequest,
            format!("the request lacks attachment {}", attachment.hash),
        )
    })?;

    Ok(format!(
        "data:{};base64,{}",
        attachment.media_type,
        STANDARD.encode(bytes)
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use hame_proto::conversation::Raw;

    fn request(messages: Vec<Message>) -> Request {
        Request {
            model: "gpt-6.2-astra".into(),
            system: None,
            messages,
            tools: vec![],
            reasoning: None,
            max_tokens: 1000,
            attachments: Default::default(),
            compact: None,
        }
    }

    fn body(request: &Request, provider: &str) -> Value {
        serde_json::to_value(ResponsesRequest::new(request, provider).unwrap()).unwrap()
    }

    fn raw(api: ApiFormat, provider: &str, json: Value) -> Raw {
        Raw {
            api,
            provider: provider.into(),
            model: "m".into(),
            json,
        }
    }

    /// Tool results are their own items in OpenAI's input, and must come back in the order
    /// they were given, around the message's other content.
    #[test]
    fn tool_results_become_function_call_outputs_in_place() {
        let user = Message {
            role: Role::User,
            content: vec![
                Block::ToolResult {
                    tool_use_id: "call_1".into(),
                    content: vec![Block::text("sunny")],
                    is_error: false,
                },
                Block::text("thanks"),
            ],
        };

        let input = body(&request(vec![user]), "openai")["input"].clone();

        assert_eq!(
            input,
            json!([
                {"type": "function_call_output", "call_id": "call_1",
                 "output": [{"type": "input_text", "text": "sunny"}]},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "thanks"}]},
            ])
        );
    }

    /// OpenAI's own items go back unchanged, except reasoning produced for another account,
    /// which that account can't read.
    #[test]
    fn its_own_items_replay_unchanged_and_reasoning_only_to_its_account() {
        let reasoning =
            json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "x"});
        let message = json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                             "content": [{"type": "output_text", "text": "Hi", "annotations": []}]});
        let reply = Message {
            role: Role::Assistant,
            content: vec![
                Block::Reasoning {
                    summary: None,
                    raw: raw(ApiFormat::OpenAiResponses, "openai", reasoning.clone()),
                },
                Block::Text {
                    text: "Hi".into(),
                    raw: Some(raw(ApiFormat::OpenAiResponses, "openai", message.clone())),
                },
            ],
        };
        let history = request(vec![reply]);

        let same = body(&history, "openai")["input"].clone();
        let other = body(&history, "openai-work")["input"].clone();

        assert_eq!(same, json!([reasoning, message]));
        assert_eq!(other, json!([message]));
    }

    /// A conversation can move from Anthropic to OpenAI: text and tool calls carry over in
    /// OpenAI's shape, and Anthropic's thinking, meaningless to OpenAI, is left out.
    #[test]
    fn an_anthropic_reply_is_rewritten_and_its_thinking_left_out() {
        let reply = Message {
            role: Role::Assistant,
            content: vec![
                Block::Reasoning {
                    summary: Some("thinking".into()),
                    raw: raw(
                        ApiFormat::AnthropicMessages,
                        "anthropic",
                        json!({"type": "thinking"}),
                    ),
                },
                Block::Text {
                    text: "Checking.".into(),
                    raw: Some(raw(
                        ApiFormat::AnthropicMessages,
                        "anthropic",
                        json!({"type": "text"}),
                    )),
                },
                Block::ToolUse {
                    id: "toolu_1".into(),
                    name: "get_weather".into(),
                    input: json!({"city": "Oslo"}),
                    complete: true,
                    raw: Some(raw(
                        ApiFormat::AnthropicMessages,
                        "anthropic",
                        json!({"type": "tool_use"}),
                    )),
                },
            ],
        };

        let input = body(&request(vec![reply]), "openai")["input"].clone();

        assert_eq!(
            input,
            json!([
                {"type": "message", "role": "assistant", "content": "Checking."},
                {"type": "function_call", "call_id": "toolu_1", "name": "get_weather",
                 "arguments": "{\"city\":\"Oslo\"}"},
            ])
        );
    }
}
