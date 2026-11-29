//! One session's runner: takes messages from the inbox and runs turns until there's
//! nothing left to do (docs/architecture/agent-loop.md).
//!
//! A turn: deliver the message, then repeat (build the request from the events, stream
//! the response, run the tools it asks for, deliver steers) until the model ends its
//! turn. The runner owns the conversation events; clients only change the inbox.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use hame_llm::{BlockKind, Event, EventStream, LlmError, Request};
use hame_permissions::Decision;
use hame_proto::control::session::{
    AbortReason, Answer, EventRecord, InputId, InputMode, LiveKind, LiveTool, PromptId,
    SessionEvent, SessionId, TurnOutcome,
};
use hame_proto::conversation::{Block, Message, StopReason};
use hame_store::{Blobs, Store, StoreError};
use serde_json::Value;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tracing::{debug, warn};
use uuid::Uuid;

use super::gate::Gate;
use super::history::{self, INTERRUPTED_TOOL};
use super::live::Live;
use super::models::{ModelChoice, ModelSource};
use crate::tools::{Tool, ToolContext, ToolOutput, Tools};

/// Limits for retries and continuations.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LoopOptions {
    /// Retries of a request that failed with a temporary error.
    pub max_retries: u32,
    /// The first retry's delay when the provider doesn't say; doubled for each retry.
    pub retry_base: Duration,
    /// Times a turn continues after a response is cut off by the token limit.
    pub max_continuations: u32,
}

impl Default for LoopOptions {
    fn default() -> Self {
        Self {
            max_retries: 3,
            retry_base: Duration::from_secs(1),
            max_continuations: 3,
        }
    }
}

/// Signals from clients to a session's runner.
#[derive(Debug)]
pub(crate) struct Control {
    /// Bumped by every interrupt. A turn is interrupted once it differs from the value
    /// when the turn started.
    interrupt: watch::Sender<u64>,
    /// Bumped by every sent message, so the runner can tell a message arrived after it
    /// last looked at the inbox.
    wakes: AtomicU64,
    /// A message sent "now": delivered next, ahead of anything waiting.
    now: Mutex<Option<InputId>>,
    /// Prompts waiting for an answer. The first answer takes the entry, so later ones
    /// find nothing.
    prompts: Mutex<HashMap<PromptId, oneshot::Sender<Answer>>>,
}

impl Control {
    pub(crate) fn new() -> Self {
        Self {
            interrupt: watch::channel(0).0,
            wakes: AtomicU64::new(0),
            now: Mutex::new(None),
            prompts: Mutex::new(HashMap::new()),
        }
    }

    /// Delivers an answer to a waiting prompt. False if nothing is waiting for it.
    pub(crate) fn answer(&self, id: PromptId, answer: Answer) -> bool {
        let waiting = self.prompts.lock().expect("control poisoned").remove(&id);
        waiting.is_some_and(|tx| tx.send(answer).is_ok())
    }

    pub(crate) fn interrupt(&self) {
        self.interrupt.send_modify(|n| *n += 1);
    }

    pub(crate) fn wake(&self) {
        self.wakes.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn wakes(&self) -> u64 {
        self.wakes.load(Ordering::SeqCst)
    }

    pub(crate) fn send_now(&self, id: InputId) {
        *self.now.lock().expect("control poisoned") = Some(id);
        self.interrupt();
    }

    fn take_now(&self) -> Option<InputId> {
        self.now.lock().expect("control poisoned").take()
    }

    fn has_now(&self) -> bool {
        self.now.lock().expect("control poisoned").is_some()
    }
}

/// What the agent is told when a person declines a call.
const DECLINED: &str =
    "The user declined this tool call, so it wasn't run and nothing was changed.";
const STOP: &str = "Stop here and wait for the user to say how to proceed.";
const NOT_RUN: &str = "Not run: the user declined another tool call in this batch.";

/// How much of a saved result the agent sees inline.
const PREVIEW_BYTES: usize = 2048;

/// A permission prompt about to be shown.
struct Prompt {
    tool_use_id: String,
    tool: String,
    detail: String,
    reason: String,
    suggestions: Vec<String>,
}

/// How a turn ended, for deciding what to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Done,
    Interrupted,
    Failed,
}

/// How reading one stream ended.
enum Streamed {
    Done {
        stop: StopReason,
        blocks: Vec<Block>,
    },
    Interrupted {
        blocks: Vec<Block>,
    },
    Failed(LlmError),
}

/// How a batch of tool calls ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolsEnd {
    /// Results recorded; the turn continues.
    Continue,
    Interrupted,
    /// The user declined a call without saying what to do instead: the agent stops.
    Stopped,
}

/// How one model response went.
enum Responded {
    Completed {
        stop: StopReason,
        blocks: Vec<Block>,
    },
    /// Interrupted; the listed tool calls were completed before the stop and need
    /// results.
    Interrupted {
        calls: Vec<String>,
    },
    Failed(String),
}

pub(crate) struct Runner {
    pub session: SessionId,
    pub store: Arc<Store>,
    pub models: Arc<dyn ModelSource>,
    pub tools: Tools,
    pub live: Arc<Live>,
    pub control: Arc<Control>,
    pub gate: Arc<dyn Gate>,
    pub options: LoopOptions,
    /// Where this session's large tool results are saved.
    pub results_dir: std::path::PathBuf,
    /// Attachments, read into each request that refers to them.
    pub blobs: Blobs,
    /// The wake count when the runner last decided what to do.
    pub seen_wakes: u64,
}

impl Runner {
    /// Runs turns while there are messages to deliver. Returns when the inbox is empty, or
    /// after an interrupted or failed turn (waiting messages then wait for the next send).
    pub(crate) async fn drain(&mut self) {
        let session = self.session;
        loop {
            self.seen_wakes = self.control.wakes();
            let next = match self.control.take_now() {
                Some(id) => Some(id),
                None => match self.store.read(move |r| r.inbox().waiting(session)).await {
                    Ok(inbox) => inbox.first().map(|item| item.id),
                    Err(e) => {
                        warn!(session = %self.session, error = %e, "can't read the inbox");
                        return;
                    }
                },
            };
            let Some(item) = next else { return };
            match self.turn(item).await {
                Ok(End::Done) => {}
                Ok(End::Interrupted | End::Failed) => {
                    // Messages sent during this turn wait for the next send, unless one
                    // was sent "now".
                    self.seen_wakes = self.control.wakes();
                    if !self.control.has_now() {
                        return;
                    }
                }
                Err(e) => {
                    warn!(session = %self.session, error = %e, "turn stopped on a store error");
                    return;
                }
            }
        }
    }

    async fn turn(&mut self, first: InputId) -> Result<End, StoreError> {
        let session = self.session;
        let since = *self.control.interrupt.borrow();
        let working_dir = self
            .store
            .read(move |r| r.sessions().get(session))
            .await?
            .map(|s| s.working_dir)
            .unwrap_or_default();
        let choice = self.models.choose(&working_dir).await;
        let (model, reasoning) = match &choice {
            Ok(c) => (c.model.clone(), c.reasoning.clone()),
            Err(_) => (String::new(), None),
        };
        match self
            .store
            .write(move |w| w.inbox().deliver(session, first))
            .await
        {
            Ok(_) => {}
            // Cancelled meanwhile: nothing to do for it.
            Err(StoreError::InputNotWaiting(_)) => return Ok(End::Done),
            Err(e) => return Err(e),
        }
        self.append(SessionEvent::TurnStarted {
            model: model.clone(),
            reasoning: reasoning.clone(),
        })
        .await?;
        let choice = match choice {
            Ok(choice) => choice,
            Err(message) => return self.end(End::Failed, Some(message)).await,
        };
        let ctx = ToolContext {
            session: self.session,
            working_dir: PathBuf::from(&working_dir),
        };

        let mut continuations = 0;
        let mut attachments = HashMap::new();
        loop {
            if self.interrupted(since) {
                return self.end(End::Interrupted, None).await;
            }
            let messages = history::messages(self.events().await?.iter().map(|r| &r.event));
            if let Err(message) = self.load_attachments(&messages, &mut attachments).await {
                return self.end(End::Failed, Some(message)).await;
            }
            let request = Request {
                model: choice.model.clone(),
                system: None,
                messages,
                tools: self.tools.defs(),
                reasoning: choice.reasoning.clone(),
                max_tokens: choice.max_tokens,
                attachments: attachments.clone(),
            };
            match self.respond(&choice, &request, since).await? {
                Responded::Interrupted { calls } => {
                    for id in calls {
                        self.interrupted_result(id).await?;
                    }
                    return self.end(End::Interrupted, None).await;
                }
                Responded::Failed(message) => return self.end(End::Failed, Some(message)).await,
                Responded::Completed { stop, blocks } => match stop {
                    StopReason::ToolUse => match self.run_tools(&blocks, &ctx, since).await? {
                        ToolsEnd::Continue => {
                            self.deliver_steers().await?;
                        }
                        ToolsEnd::Interrupted => return self.end(End::Interrupted, None).await,
                        ToolsEnd::Stopped => return self.end(End::Done, None).await,
                    },
                    StopReason::EndTurn | StopReason::StopSequence | StopReason::Other { .. } => {
                        // A steer that arrived as the model finished continues the turn.
                        if self.deliver_steers().await? == 0 {
                            return self.end(End::Done, None).await;
                        }
                    }
                    StopReason::MaxTokens => {
                        continuations += 1;
                        if continuations > self.options.max_continuations {
                            let message = "the model's responses kept hitting the output token \
                                           limit"
                                .to_string();
                            return self.end(End::Failed, Some(message)).await;
                        }
                    }
                    // A provider-side tool needs another round trip.
                    StopReason::PauseTurn => {}
                    StopReason::Refusal { category } => {
                        let message = match category {
                            Some(category) => {
                                format!("the model declined to continue ({category})")
                            }
                            None => "the model declined to continue".to_string(),
                        };
                        return self.end(End::Failed, Some(message)).await;
                    }
                },
            }
        }
    }

    /// Streams one response, retrying temporary failures.
    async fn respond(
        &self,
        choice: &ModelChoice,
        request: &Request,
        since: u64,
    ) -> Result<Responded, StoreError> {
        let mut interrupt = self.control.interrupt.subscribe();
        let mut attempt = 0;
        loop {
            let started = tokio::select! {
                started = choice.provider.stream(request) => started,
                () = interrupted(&mut interrupt, since) => {
                    return Ok(Responded::Interrupted { calls: Vec::new() });
                }
            };
            let stream = match started {
                Ok(stream) => stream,
                Err(e) => {
                    if e.retryable() && attempt < self.options.max_retries {
                        attempt += 1;
                        if !self.back_off(attempt, &e, since).await {
                            return Ok(Responded::Interrupted { calls: Vec::new() });
                        }
                        continue;
                    }
                    return Ok(Responded::Failed(e.message));
                }
            };

            let started = self
                .append(SessionEvent::ResponseStarted {
                    model: choice.model.clone(),
                })
                .await?;
            self.live.response_started(started);
            let error = match self.stream_response(stream, &mut interrupt, since).await? {
                Streamed::Done { stop, blocks } => {
                    return Ok(Responded::Completed { stop, blocks });
                }
                Streamed::Interrupted { blocks } => return self.abort_interrupted(blocks).await,
                Streamed::Failed(error) => error,
            };
            // Failed mid-response: drop it from the conversation and maybe retry.
            self.append(SessionEvent::ResponseAborted {
                reason: AbortReason::Error,
            })
            .await?;
            self.live.response_ended();
            if error.retryable() && attempt < self.options.max_retries {
                attempt += 1;
                if !self.back_off(attempt, &error, since).await {
                    return Ok(Responded::Interrupted { calls: Vec::new() });
                }
                continue;
            }
            return Ok(Responded::Failed(error.message));
        }
    }

    /// Reads one response's stream to its end, storing blocks as they complete and sending
    /// deltas live.
    async fn stream_response(
        &self,
        mut stream: EventStream,
        interrupt: &mut watch::Receiver<u64>,
        since: u64,
    ) -> Result<Streamed, StoreError> {
        let mut blocks = Vec::new();
        loop {
            let event = tokio::select! {
                event = stream.next() => event,
                () = interrupted(interrupt, since) => return Ok(Streamed::Interrupted { blocks }),
            };
            match event {
                Some(Ok(Event::BlockStart { index, kind })) => {
                    let (kind, tool) = match kind {
                        BlockKind::Text => (LiveKind::Text, None),
                        BlockKind::Reasoning => (LiveKind::Reasoning, None),
                        BlockKind::ToolUse { id, name } => {
                            (LiveKind::ToolInput, Some(LiveTool { id, name }))
                        }
                        BlockKind::Other(_) => continue,
                    };
                    self.live.block_started(index, kind, tool);
                }
                Some(Ok(
                    Event::TextDelta { index, text }
                    | Event::ReasoningDelta { index, text }
                    | Event::ToolInputDelta {
                        index,
                        partial_json: text,
                    },
                )) => self.live.delta(index, &text),
                Some(Ok(Event::BlockStop { index, block })) => {
                    self.append(SessionEvent::BlockCompleted {
                        index,
                        block: block.clone(),
                    })
                    .await?;
                    self.live.block_done(index);
                    blocks.push(block);
                }
                Some(Ok(Event::Done(completion))) => {
                    self.append(SessionEvent::ResponseCompleted {
                        stop: completion.stop.clone(),
                        usage: completion.usage,
                    })
                    .await?;
                    self.live.response_ended();
                    return Ok(Streamed::Done {
                        stop: completion.stop,
                        blocks,
                    });
                }
                Some(Ok(Event::MessageStart { .. } | Event::Usage(_))) => {}
                Some(Err(e)) => return Ok(Streamed::Failed(e)),
                None => {
                    return Ok(Streamed::Failed(LlmError::new(
                        hame_llm::ErrorKind::Network,
                        "the response stream ended early",
                    )));
                }
            }
        }
    }

    /// Records an interrupted response, keeping the text the user already saw.
    async fn abort_interrupted(&self, mut blocks: Vec<Block>) -> Result<Responded, StoreError> {
        for (index, text) in self.live.open_text() {
            let block = Block::text(text);
            self.append(SessionEvent::BlockCompleted {
                index,
                block: block.clone(),
            })
            .await?;
            blocks.push(block);
        }
        self.append(SessionEvent::ResponseAborted {
            reason: AbortReason::Interrupted,
        })
        .await?;
        self.live.response_ended();
        let calls = blocks
            .iter()
            .filter_map(|b| match b {
                Block::ToolUse { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        Ok(Responded::Interrupted { calls })
    }

    /// Waits before a retry. Returns false if interrupted while waiting.
    async fn back_off(&self, attempt: u32, error: &LlmError, since: u64) -> bool {
        let delay = error
            .retry_after
            .unwrap_or_else(|| self.options.retry_base * 2u32.saturating_pow(attempt - 1));
        let retry_at = hame_now_ms() + i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
        debug!(session = %self.session, attempt, ?delay, error = %error, "retrying model request");
        self.live
            .retrying(attempt, self.options.max_retries, retry_at, &error.message);
        let mut interrupt = self.control.interrupt.subscribe();
        tokio::select! {
            () = tokio::time::sleep(delay) => true,
            () = interrupted(&mut interrupt, since) => false,
        }
    }

    /// Checks each of a response's tool calls (asking a person when needed, one prompt at
    /// a time, in order), then runs the allowed ones in parallel and records every result.
    async fn run_tools(
        &self,
        blocks: &[Block],
        ctx: &ToolContext,
        since: u64,
    ) -> Result<ToolsEnd, StoreError> {
        let working_dir = ctx.working_dir.display().to_string();
        let mut approved = Vec::new();
        let mut stopped = false;
        let calls = blocks.iter().filter_map(|b| match b {
            Block::ToolUse {
                id,
                name,
                input,
                complete,
                ..
            } => Some((id, name, input, *complete)),
            _ => None,
        });
        let mut unchecked: Vec<String> = calls.clone().map(|(id, ..)| id.clone()).collect();
        for (id, name, input, complete) in calls {
            unchecked.retain(|other| other != id);
            if stopped {
                self.tool_result(id.clone(), ToolOutput::error(NOT_RUN))
                    .await?;
                continue;
            }
            let tool = match (self.tools.get(name), complete) {
                (_, false) => {
                    let output =
                        ToolOutput::error("The tool input was incomplete, so it wasn't run.");
                    self.tool_result(id.clone(), output).await?;
                    continue;
                }
                (None, true) => {
                    let output = ToolOutput::error(format!("There's no tool named `{name}`."));
                    self.tool_result(id.clone(), output).await?;
                    continue;
                }
                (Some(tool), true) => tool,
            };
            let access = tool.access(input, ctx);
            match self
                .gate
                .check(self.session, &working_dir, name, &access)
                .await
            {
                Decision::Allow => approved.push((id.clone(), tool, input.clone())),
                Decision::Deny { reason } => {
                    let output = ToolOutput::error(format!("Permission denied: {reason}."));
                    self.tool_result(id.clone(), output).await?;
                }
                Decision::Ask {
                    reason,
                    suggestions,
                } => {
                    let prompt = Prompt {
                        tool_use_id: id.clone(),
                        tool: name.clone(),
                        detail: access.detail(input),
                        reason,
                        suggestions,
                    };
                    match self.ask(prompt, since).await? {
                        None => {
                            // Interrupted while waiting: nothing in this batch runs.
                            let pending = std::iter::once(id.clone())
                                .chain(unchecked)
                                .chain(approved.into_iter().map(|(id, ..)| id));
                            for id in pending {
                                self.interrupted_result(id).await?;
                            }
                            return Ok(ToolsEnd::Interrupted);
                        }
                        Some(Answer::Allow { remember }) => {
                            if let Some(remember) = &remember
                                && let Err(e) = self
                                    .gate
                                    .remember(self.session, &working_dir, remember)
                                    .await
                            {
                                warn!(session = %self.session, error = %e, "couldn't store a grant");
                            }
                            approved.push((id.clone(), tool, input.clone()));
                        }
                        Some(Answer::Deny {
                            message: Some(message),
                        }) => {
                            let output =
                                ToolOutput::error(format!("{DECLINED} They said: {message}"));
                            self.tool_result(id.clone(), output).await?;
                        }
                        Some(Answer::Deny { message: None }) => {
                            let output = ToolOutput::error(format!("{DECLINED} {STOP}"));
                            self.tool_result(id.clone(), output).await?;
                            stopped = true;
                        }
                    }
                }
            }
        }
        if stopped {
            // Nothing runs after the user said no without saying what to do instead.
            for (id, ..) in approved {
                self.tool_result(id, ToolOutput::error(NOT_RUN)).await?;
            }
            return Ok(ToolsEnd::Stopped);
        }
        self.run_approved(approved, ctx, since).await
    }

    /// Runs approved calls in parallel and records each result. On an interrupt, the
    /// calls still running are stopped and get an "interrupted" result.
    async fn run_approved(
        &self,
        approved: Vec<(String, Arc<dyn Tool>, Value)>,
        ctx: &ToolContext,
        since: u64,
    ) -> Result<ToolsEnd, StoreError> {
        let mut running = JoinSet::new();
        let mut calls = HashMap::new();
        for (id, tool, input) in approved {
            let ctx = ctx.clone();
            let limit = tool.result_limit();
            let handle = running.spawn(async move { tool.run(input, ctx).await });
            calls.insert(handle.id(), (id, limit));
        }
        let mut interrupt = self.control.interrupt.subscribe();
        loop {
            let joined = tokio::select! {
                joined = running.join_next_with_id() => joined,
                () = interrupted(&mut interrupt, since) => {
                    // Dropping the futures stops the tools.
                    running.abort_all();
                    for (id, _) in calls.into_values() {
                        self.interrupted_result(id).await?;
                    }
                    return Ok(ToolsEnd::Interrupted);
                }
            };
            let (task, output) = match joined {
                None => return Ok(ToolsEnd::Continue),
                Some(Ok((task, output))) => (task, output),
                Some(Err(e)) => (
                    e.id(),
                    ToolOutput::error(format!("The tool failed unexpectedly: {e}")),
                ),
            };
            if let Some((id, limit)) = calls.remove(&task) {
                let output = match limit {
                    Some(limit) => self.fit(&id, output, limit).await,
                    None => output,
                };
                self.tool_result(id, output).await?;
            }
        }
    }

    /// A result whose text is longer than `limit` characters is saved to a file in the
    /// session's results folder, and the agent gets a preview with the path.
    async fn fit(&self, tool_use_id: &str, output: ToolOutput, limit: usize) -> ToolOutput {
        let text: String = output
            .content
            .iter()
            .filter_map(|b| match b {
                Block::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        if text.chars().count() <= limit {
            return output;
        }
        let path = self.results_dir.join(format!("{tool_use_id}.txt"));
        let saved = {
            let (path, text) = (path.clone(), text.clone());
            tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(path.parent().expect("results path has a folder"))?;
                std::fs::write(&path, text)
            })
            .await
        };
        if !matches!(saved, Ok(Ok(()))) {
            warn!(session = %self.session, path = %path.display(), "couldn't save a large tool result");
            return output;
        }
        let mut cut = PREVIEW_BYTES.min(text.len());
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        ToolOutput {
            content: vec![Block::text(format!(
                "The output was too large to show ({} KB), so it was saved to {}. Read it in                  pieces with Read's `offset` and `limit`, or search it with Grep.

The first                  2 KB:
{}
…",
                text.len() / 1024,
                path.display(),
                &text[..cut]
            ))],
            is_error: output.is_error,
        }
    }

    /// Asks a person about a call and waits for the answer. `None` if the turn is
    /// interrupted first.
    async fn ask(&self, prompt: Prompt, since: u64) -> Result<Option<Answer>, StoreError> {
        let id = Uuid::now_v7();
        let (tx, rx) = oneshot::channel();
        // Registered before the request is visible, so no answer can arrive unheard.
        self.control
            .prompts
            .lock()
            .expect("control poisoned")
            .insert(id, tx);
        self.append(SessionEvent::PermissionRequested {
            id,
            tool_use_id: prompt.tool_use_id,
            tool: prompt.tool,
            detail: prompt.detail,
            reason: prompt.reason,
            suggestions: prompt.suggestions,
        })
        .await?;
        let mut interrupt = self.control.interrupt.subscribe();
        let answer = tokio::select! {
            answer = rx => answer.ok(),
            () = interrupted(&mut interrupt, since) => None,
        };
        let Some(answer) = answer else {
            self.control
                .prompts
                .lock()
                .expect("control poisoned")
                .remove(&id);
            return Ok(None);
        };
        self.append(SessionEvent::PermissionAnswered {
            id,
            answer: answer.clone(),
        })
        .await?;
        Ok(Some(answer))
    }

    /// Delivers every waiting steer, in order. Returns how many were delivered.
    async fn deliver_steers(&self) -> Result<usize, StoreError> {
        let session = self.session;
        let mut delivered = 0;
        for item in self.store.read(move |r| r.inbox().waiting(session)).await? {
            if item.mode != InputMode::Steer {
                continue;
            }
            match self
                .store
                .write(move |w| w.inbox().deliver(session, item.id))
                .await
            {
                Ok(_) => delivered += 1,
                Err(StoreError::InputNotWaiting(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(delivered)
    }

    async fn tool_result(&self, tool_use_id: String, output: ToolOutput) -> Result<(), StoreError> {
        self.append(SessionEvent::ToolResult {
            tool_use_id,
            content: output.content,
            is_error: output.is_error,
        })
        .await
        .map(|_| ())
    }

    async fn interrupted_result(&self, tool_use_id: String) -> Result<(), StoreError> {
        self.tool_result(tool_use_id, ToolOutput::error(INTERRUPTED_TOOL))
            .await
    }

    async fn end(&self, end: End, message: Option<String>) -> Result<End, StoreError> {
        let outcome = match end {
            End::Done => TurnOutcome::Done,
            End::Interrupted => TurnOutcome::Interrupted,
            End::Failed => TurnOutcome::Failed {
                message: message.unwrap_or_else(|| "the turn failed".into()),
            },
        };
        self.append(SessionEvent::TurnEnded { outcome }).await?;
        Ok(end)
    }

    fn interrupted(&self, since: u64) -> bool {
        *self.control.interrupt.borrow() != since
    }

    /// Reads the attachments `messages` refer to that `loaded` doesn't hold yet. A turn keeps
    /// what it loaded, so each round of tool calls reads only new attachments.
    async fn load_attachments(
        &self,
        messages: &[Message],
        loaded: &mut HashMap<String, Bytes>,
    ) -> Result<(), String> {
        let missing: HashSet<String> = messages
            .iter()
            .flat_map(|m| &m.content)
            .flat_map(Block::attachments)
            .map(|a| a.hash.clone())
            .filter(|hash| !loaded.contains_key(hash))
            .collect();
        let blobs = self.blobs.clone();

        let read = tokio::task::spawn_blocking(move || {
            missing
                .into_iter()
                .map(|hash| match blobs.get(&hash) {
                    Ok(Some(bytes)) => Ok((hash, Bytes::from(bytes))),
                    Ok(None) => Err(format!("attachment {hash} is missing from the store")),
                    Err(e) => Err(format!("reading attachment {hash}: {e}")),
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .await
        .map_err(|e| format!("reading attachments: {e}"))??;
        loaded.extend(read);

        Ok(())
    }

    /// Appends an event and returns its `seq`.
    async fn append(&self, event: SessionEvent) -> Result<u64, StoreError> {
        let session = self.session;
        let written = self
            .store
            .write(move |w| w.sessions().append(session, event))
            .await?;
        Ok(written.record.map_or(written.session.last_seq, |r| r.seq))
    }

    async fn events(&self) -> Result<Vec<EventRecord>, StoreError> {
        all_events(&self.store, self.session).await
    }
}

/// Every stored event of a session, oldest first.
pub(crate) async fn all_events(
    store: &Arc<Store>,
    session: SessionId,
) -> Result<Vec<EventRecord>, StoreError> {
    const PAGE: usize = 1000;
    let mut events = Vec::new();
    loop {
        let after = events.last().map_or(0, |r: &EventRecord| r.seq);
        let page = store
            .read(move |r| r.sessions().events_after(session, after, PAGE))
            .await?;
        let done = page.len() < PAGE;
        events.extend(page);
        if done {
            return Ok(events);
        }
    }
}

/// Resolves once the interrupt counter differs from `since`.
async fn interrupted(rx: &mut watch::Receiver<u64>, since: u64) {
    loop {
        if *rx.borrow_and_update() != since {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn hame_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
