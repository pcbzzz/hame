//! Compacting a session's conversation by summarizing it (docs/architecture/models.md#compaction).
//! The provider writes the summary when it can (Anthropic's on-demand compaction), else the
//! session's model does. Either is recorded as a `session.compacted` event, and the next
//! request starts from it.

use std::collections::HashMap;

use futures_util::StreamExt;
use hame_llm::{Completion, Event, LlmError, Request};
use hame_proto::control::session::SessionEvent;
use hame_proto::conversation::{Block, Message, Role};
use hame_store::StoreError;
use tokio::sync::watch;
use tracing::warn;

use super::history;
use super::models::ModelChoice;
use super::runner::{Runner, Waited, interrupted};

/// Used when config sets no threshold: Anthropic's default trigger for its own compaction.
pub(crate) const DEFAULT_THRESHOLD: u64 = 150_000;

/// What the summary must keep, worded after Anthropic's guidance for Claude models. The
/// last sentence matters: the request carries the session's tools, and without it the
/// model sometimes calls one instead of writing the summary.
const SUMMARY_PROMPT: &str = "Summarize this conversation inside <summary></summary> tags, so \
     it can be continued from the summary alone without redoing work or being given the same \
     context and constraints again. Keep: (1) problems that came up and how they were handled; \
     (2) approaches raised, tried or set aside, and why; (3) everything asked for, decided, \
     agreed, ruled out or stated as a preference or constraint, exactly as stated; (4) where \
     things stand now: what's done and settled; (5) what's still open, promised or expected \
     next; (6) details that would be hard to recover, such as names, numbers, paths, commands, \
     exact wording and links, kept exactly. Be complete on these even if it makes the summary \
     long, and brief on everything else. Keep what the user said close to their own words; \
     your own explanations can shrink to what they concluded or produced. Don't call any \
     tools: answer with text only.";

/// How a compaction ended.
pub(super) enum Compacted {
    Done,
    /// Nothing has been said yet.
    Empty,
    Interrupted,
    Paused,
    Failed(String),
}

impl Runner {
    /// Compacts when the conversation has grown past the threshold since the last
    /// compaction. A failure is logged and the conversation carries on uncompacted.
    pub(super) async fn compact_if_large(
        &self,
        choice: &ModelChoice,
        since: u64,
    ) -> Result<Compacted, StoreError> {
        let events = self.events().await?;
        let large = history::size(events.iter().map(|r| &r.event))
            .is_some_and(|size| size >= choice.compact_at);
        if !large {
            return Ok(Compacted::Done);
        }

        let compacted = self.compact(choice, since).await?;
        if let Compacted::Failed(message) = &compacted {
            warn!(session = %self.session, %message, "couldn't compact the conversation");
        }

        Ok(compacted)
    }

    /// Summarizes the conversation so far and records the summary. A provider that can
    /// compact writes it; if it can't or fails, the session's model writes it.
    pub(super) async fn compact(
        &self,
        choice: &ModelChoice,
        since: u64,
    ) -> Result<Compacted, StoreError> {
        let events = self.events().await?;
        let messages = history::messages(events.iter().map(|r| &r.event));
        if messages.is_empty() {
            return Ok(Compacted::Empty);
        }
        let mut attachments = HashMap::new();
        if let Err(message) = self.load_attachments(&messages, &mut attachments).await {
            return Ok(Compacted::Failed(message));
        }

        // The same system prompt and tools as the conversation's requests, so this one
        // reads them from the prompt cache.
        let mut request = Request {
            model: choice.model.clone(),
            system: self.context.instructions(),
            messages,
            tools: self.tools.defs(),
            reasoning: choice.reasoning.clone(),
            max_tokens: choice.max_tokens,
            attachments,
            compact: None,
        };
        if choice.provider.compacts() {
            request.compact = Some(SUMMARY_PROMPT.into());
            match self.summarize(choice, &request, since).await {
                Waited::Done(Ok(completion)) => match provider_summary(completion) {
                    Some(event) => {
                        self.append(event).await?;
                        return Ok(Compacted::Done);
                    }
                    None => warn!(session = %self.session, "the provider wrote no summary"),
                },
                Waited::Done(Err(message)) => {
                    warn!(session = %self.session, %message, "the provider couldn't compact");
                }
                Waited::Interrupted => return Ok(Compacted::Interrupted),
                Waited::Paused => return Ok(Compacted::Paused),
            }
            request.compact = None;
        }

        ask_for_summary(&mut request.messages);
        let completion = match self.summarize(choice, &request, since).await {
            Waited::Done(Ok(completion)) => completion,
            Waited::Done(Err(message)) => return Ok(Compacted::Failed(message)),
            Waited::Interrupted => return Ok(Compacted::Interrupted),
            Waited::Paused => return Ok(Compacted::Paused),
        };
        let text: String = completion
            .message
            .content
            .iter()
            .filter_map(|b| match b {
                Block::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let Some(summary) = summary_in(&text) else {
            return Ok(Compacted::Failed("the model wrote no summary".into()));
        };
        self.append(SessionEvent::Compacted {
            summary,
            raw: None,
            usage: completion.usage,
        })
        .await?;

        Ok(Compacted::Done)
    }

    /// Streams a summary request to its end, retrying temporary failures. The response
    /// isn't part of the conversation, so nothing of it is recorded but the summary.
    async fn summarize(
        &self,
        choice: &ModelChoice,
        request: &Request,
        since: u64,
    ) -> Waited<Result<Completion, String>> {
        let mut interrupt = self.control.interrupts();
        let mut attempt = 0;
        loop {
            let error = match read(choice, request, &mut interrupt, since).await {
                Waited::Done(Ok(completion)) => return Waited::Done(Ok(completion)),
                Waited::Done(Err(error)) => error,
                Waited::Interrupted => return Waited::Interrupted,
                Waited::Paused => return Waited::Paused,
            };
            if !error.retryable() || attempt >= self.options.max_retries {
                return Waited::Done(Err(error.message));
            }
            attempt += 1;
            match self.back_off(attempt, &error, since).await {
                Waited::Done(()) => {}
                Waited::Interrupted => return Waited::Interrupted,
                Waited::Paused => return Waited::Paused,
            }
        }
    }
}

/// The event recording a provider's compaction block, if it wrote a summary.
fn provider_summary(completion: Completion) -> Option<SessionEvent> {
    completion
        .message
        .content
        .into_iter()
        .find_map(|block| match block {
            Block::Compaction { summary, raw } => Some(SessionEvent::Compacted {
                summary: summary_in(&summary)?,
                raw,
                usage: completion.usage,
            }),
            _ => None,
        })
}

/// One attempt at a summary request.
async fn read(
    choice: &ModelChoice,
    request: &Request,
    interrupt: &mut watch::Receiver<u64>,
    since: u64,
) -> Waited<Result<Completion, LlmError>> {
    let started = tokio::select! {
        started = choice.provider.stream(request) => started,
        () = interrupted(interrupt, since) => return Waited::Interrupted,
    };
    let mut stream = match started {
        Ok(stream) => stream,
        Err(e) => return Waited::Done(Err(e)),
    };

    loop {
        let event = tokio::select! {
            event = stream.next() => event,
            () = interrupted(interrupt, since) => return Waited::Interrupted,
        };
        match event {
            Some(Ok(Event::Done(completion))) => return Waited::Done(Ok(completion)),
            Some(Ok(_)) => {}
            Some(Err(e)) => return Waited::Done(Err(e)),
            None => return Waited::Done(Err(LlmError::network("the response stream ended early"))),
        }
    }
}

/// Adds the summary request as the conversation's last user message.
fn ask_for_summary(messages: &mut Vec<Message>) {
    let ask = Block::text(SUMMARY_PROMPT);
    match messages.last_mut() {
        Some(last) if last.role == Role::User => last.content.push(ask),
        _ => messages.push(Message {
            role: Role::User,
            content: vec![ask],
        }),
    }
}

/// The text inside the response's `<summary>` tags, or all of it when the model left them
/// out; `None` when that's empty.
fn summary_in(text: &str) -> Option<String> {
    let inside = text
        .split_once("<summary>")
        .and_then(|(_, rest)| rest.rsplit_once("</summary>"))
        .map_or(text, |(inside, _)| inside);
    let summary = inside.trim();

    (!summary.is_empty()).then(|| summary.to_string())
}
