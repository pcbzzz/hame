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
    AbortReason, Answer, EventRecord, InputId, InputKind, InputMode, LiveKind, LiveTool, PromptId,
    Question, QuestionReply, SessionEvent, SessionId, SessionInfo, TurnOutcome, Verdict,
};
use hame_proto::conversation::{Block, Message, StopReason};
use hame_store::{Blobs, Store, StoreError};
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tracing::{debug, warn};
use uuid::Uuid;

use super::compaction::Compacted;
use super::context::{self, ContextSource};
use super::gate::Gate;
use super::history::{self, Paused, Prior};
use super::live::Live;
use super::models::{ModelChoice, ModelSource};
use super::review::{self, Reviewer};
use crate::tools::{ANSWERS, Access, INTERRUPTED_TOOL, Tool, ToolContext, ToolOutput, Tools};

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
    /// Questions waiting for a reply, the same way.
    questions: Mutex<HashMap<PromptId, oneshot::Sender<QuestionReply>>>,
}

impl Control {
    pub(crate) fn new() -> Self {
        Self {
            interrupt: watch::channel(0).0,
            wakes: AtomicU64::new(0),
            now: Mutex::new(None),
            prompts: Mutex::new(HashMap::new()),
            questions: Mutex::new(HashMap::new()),
        }
    }

    /// Delivers an answer to a waiting prompt. False if nothing is waiting for it.
    pub(crate) fn answer(&self, id: PromptId, answer: Answer) -> bool {
        let waiting = self.prompts.lock().expect("control poisoned").remove(&id);
        waiting.is_some_and(|tx| tx.send(answer).is_ok())
    }

    /// Delivers a reply to waiting questions. False if nothing is waiting for it.
    pub(crate) fn reply(&self, id: PromptId, reply: QuestionReply) -> bool {
        let waiting = self.questions.lock().expect("control poisoned").remove(&id);
        waiting.is_some_and(|tx| tx.send(reply).is_ok())
    }

    pub(crate) fn interrupt(&self) {
        self.interrupt.send_modify(|n| *n += 1);
    }

    /// Watches the interrupt counter.
    pub(super) fn interrupts(&self) -> watch::Receiver<u64> {
        self.interrupt.subscribe()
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
const NOT_ANSWERED: &str = "The user declined to answer these questions.";
/// What the agent is told when the reviewer blocks a call, after its reason.
const BLOCKED: &str = "Don't work around this block, such as with another command that does the \
                       same thing: carry on with what isn't blocked, or ask the user.";
const UNWATCHED: &str = "Auto mode's reviewer has blocked several calls, so this one needs the \
                         user's approval, and no one is connected to give it.";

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

/// What became of a call sent to auto mode's reviewer.
enum Reviewed {
    Allowed,
    /// Not run; the agent is told this.
    Blocked(String),
    /// Repeated blocks: a person decides instead.
    Ask,
    /// Repeated blocks, and no client to ask.
    Unwatched,
    Interrupted,
}

/// How a turn ended, for deciding what to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Done,
    Interrupted,
    Failed,
    /// Stopped at a safe point for a restart; the next daemon continues it.
    Paused,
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
    Paused,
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
    Paused,
}

/// How waiting on a person, or before a retry, ended.
pub(super) enum Waited<T> {
    Done(T),
    Interrupted,
    Paused,
}

impl<T> Waited<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> Waited<U> {
        match self {
            Waited::Done(value) => Waited::Done(f(value)),
            Waited::Interrupted => Waited::Interrupted,
            Waited::Paused => Waited::Paused,
        }
    }
}

/// A person's reply to a call: a permission answer, or answers to its questions.
enum Reply {
    Permission(Answer),
    Question(QuestionReply),
}

pub(crate) struct Runner {
    pub session: SessionId,
    pub context: Arc<dyn ContextSource>,
    pub store: Arc<Store>,
    pub models: Arc<dyn ModelSource>,
    pub tools: Tools,
    pub live: Arc<Live>,
    pub control: Arc<Control>,
    pub gate: Arc<dyn Gate>,
    pub reviewer: Arc<dyn Reviewer>,
    pub options: LoopOptions,
    /// Where this session's large tool results are saved.
    pub results_dir: PathBuf,
    /// Attachments, read into each request that refers to them.
    pub blobs: Blobs,
    /// The wake count when the runner last decided what to do.
    pub seen_wakes: u64,
    /// Set for a restart: the runner stops at the next safe point.
    pub pause: watch::Receiver<bool>,
}

impl Runner {
    /// Runs turns while there are messages to deliver. Returns when the inbox is empty, or
    /// after an interrupted or failed turn (waiting messages then wait for the next send).
    /// True if it stopped for a restart.
    pub(crate) async fn drain(&mut self) -> bool {
        let session = self.session;
        loop {
            if self.paused() {
                return true;
            }
            self.seen_wakes = self.control.wakes();
            let next = match self.control.take_now() {
                Some(id) => Some(id),
                None => match self.store.read(move |r| r.inbox().waiting(session)).await {
                    Ok(inbox) => inbox.first().map(|item| item.id),
                    Err(e) => {
                        warn!(session = %self.session, error = %e, "can't read the inbox");
                        return false;
                    }
                },
            };
            let Some(item) = next else { return false };
            match self.turn(item).await {
                Ok(End::Done) => {}
                Ok(End::Paused) => return true,
                Ok(End::Interrupted | End::Failed) => {
                    // Messages sent during this turn wait for the next send, unless one
                    // was sent "now".
                    self.seen_wakes = self.control.wakes();
                    if !self.control.has_now() {
                        return false;
                    }
                }
                Err(e) => {
                    warn!(session = %self.session, error = %e, "turn stopped on a store error");
                    return false;
                }
            }
        }
    }

    /// Continues the turn a restart paused, if one is open, then delivers the inbox as
    /// `drain` does. True if it stopped for a restart again.
    pub(crate) async fn resume(&mut self) -> bool {
        self.seen_wakes = self.control.wakes();
        match self.resume_turn().await {
            Ok(Some(End::Paused)) => true,
            Ok(Some(End::Interrupted | End::Failed)) => false,
            Ok(None | Some(End::Done)) => self.drain().await,
            Err(e) => {
                warn!(session = %self.session, error = %e, "couldn't resume the turn");
                false
            }
        }
    }

    async fn resume_turn(&mut self) -> Result<Option<End>, StoreError> {
        let events = self.events().await?;
        let Some(paused) = Paused::of(events.iter().map(|r| &r.event)) else {
            return Ok(None);
        };
        let compaction = history::open_compaction(events.iter().map(|r| &r.event));
        let since = *self.control.interrupt.borrow();
        let info = self.info().await?;
        let choice = match self.models.choose(&info).await {
            Ok(choice) => choice,
            Err(message) => return self.end(TurnOutcome::Failed { message }).await.map(Some),
        };
        match compaction {
            Some(true) => return self.end(TurnOutcome::Done).await.map(Some),
            Some(false) => return self.compact_turn(&choice, since).await.map(Some),
            None => {}
        }

        self.work(&choice, since, Some(paused)).await.map(Some)
    }

    /// Where the next batch of tool calls runs: the session's current folder.
    async fn context(&self) -> Result<ToolContext, StoreError> {
        let session = self.session;
        let info = self
            .store
            .read(move |r| r.sessions().get(session))
            .await?
            .ok_or(StoreError::NotFound(session))?;

        Ok(ToolContext {
            session,
            call: String::new(),
            working_dir: PathBuf::from(info.current_dir),
            pause: self.pause.clone(),
        })
    }

    async fn info(&self) -> Result<SessionInfo, StoreError> {
        let session = self.session;

        self.store
            .read(move |r| r.sessions().get(session))
            .await?
            .ok_or(StoreError::NotFound(session))
    }

    async fn turn(&mut self, first: InputId) -> Result<End, StoreError> {
        let session = self.session;
        let since = *self.control.interrupt.borrow();
        let info = self.info().await?;
        let choice = self.models.choose(&info).await;
        let (model, reasoning) = match &choice {
            Ok(c) => (c.name.clone(), c.reasoning.clone()),
            Err(_) => (String::new(), None),
        };
        let waiting = self.store.read(move |r| r.inbox().waiting(session)).await?;
        let Some(item) = waiting.into_iter().find(|item| item.id == first) else {
            // Cancelled meanwhile: nothing to do for it.
            return Ok(End::Done);
        };
        let asked_to_compact = item.kind == InputKind::Compact;

        // A conversation grown too large is compacted before the new message, which then
        // reaches the model in its own words.
        if let Ok(choice) = &choice
            && !asked_to_compact
        {
            match self.compact_if_large(choice, since).await? {
                Compacted::Interrupted => return Ok(End::Interrupted),
                Compacted::Paused => return Ok(End::Paused),
                Compacted::Done | Compacted::Empty | Compacted::Failed(_) => {}
            }
        }
        match self
            .store
            .write(move |w| w.inbox().deliver(session, first))
            .await
        {
            Ok(_) => {}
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
            Err(message) => return self.end(TurnOutcome::Failed { message }).await,
        };
        if asked_to_compact {
            return self.compact_turn(&choice, since).await;
        }

        self.work(&choice, since, None).await
    }

    /// A turn asked for with `session.compact`: the summary and nothing else.
    async fn compact_turn(&self, choice: &ModelChoice, since: u64) -> Result<End, StoreError> {
        let outcome = match self.compact(choice, since).await? {
            Compacted::Done => TurnOutcome::Done,
            Compacted::Empty => TurnOutcome::Failed {
                message: "there's nothing to compact yet".into(),
            },
            Compacted::Interrupted => TurnOutcome::Interrupted,
            Compacted::Paused => return Ok(End::Paused),
            Compacted::Failed(message) => TurnOutcome::Failed {
                message: format!("couldn't compact the conversation: {message}"),
            },
        };

        self.end(outcome).await
    }

    /// The turn's loop: request, run the tools asked for, deliver steers, until the model
    /// ends the turn. A turn paused by a restart starts with the batch it left, if any.
    async fn work(
        &self,
        choice: &ModelChoice,
        since: u64,
        mut paused: Option<Paused>,
    ) -> Result<End, StoreError> {
        let mut continuations = 0;
        let mut attachments = HashMap::new();
        loop {
            if self.interrupted(since) {
                return self.end(TurnOutcome::Interrupted).await;
            }
            let (stop, blocks, prior) = match paused.take() {
                Some(Paused {
                    batch: Some(blocks),
                    prior,
                }) => (StopReason::ToolUse, blocks, prior),
                _ => {
                    if self.paused() {
                        return Ok(End::Paused);
                    }
                    match self.compact_if_large(choice, since).await? {
                        Compacted::Interrupted => return self.end(TurnOutcome::Interrupted).await,
                        Compacted::Paused => return Ok(End::Paused),
                        Compacted::Done | Compacted::Empty | Compacted::Failed(_) => {}
                    }
                    self.update_context().await?;
                    let messages = history::messages(self.events().await?.iter().map(|r| &r.event));
                    if let Err(message) = self.load_attachments(&messages, &mut attachments).await {
                        return self.end(TurnOutcome::Failed { message }).await;
                    }
                    let request = Request {
                        model: choice.model.clone(),
                        system: self.context.instructions(),
                        messages,
                        tools: self.tools.defs(),
                        reasoning: choice.reasoning.clone(),
                        max_tokens: choice.max_tokens,
                        attachments: attachments.clone(),
                        compact: None,
                    };
                    match self.respond(choice, &request, since).await? {
                        Responded::Completed { stop, blocks } => (stop, blocks, Prior::default()),
                        Responded::Interrupted { calls } => {
                            for id in calls {
                                self.interrupted_result(id).await?;
                            }
                            return self.end(TurnOutcome::Interrupted).await;
                        }
                        Responded::Failed(message) => {
                            return self.end(TurnOutcome::Failed { message }).await;
                        }
                        Responded::Paused => return Ok(End::Paused),
                    }
                }
            };

            match stop {
                StopReason::ToolUse => {
                    if self.paused() {
                        return Ok(End::Paused);
                    }
                    let ctx = self.context().await?;
                    match self.run_tools(&blocks, &ctx, since, &prior).await? {
                        ToolsEnd::Continue => {
                            self.deliver_steers().await?;
                        }
                        ToolsEnd::Interrupted => {
                            return self.end(TurnOutcome::Interrupted).await;
                        }
                        ToolsEnd::Stopped => return self.end(TurnOutcome::Done).await,
                        ToolsEnd::Paused => return Ok(End::Paused),
                    }
                }
                StopReason::EndTurn | StopReason::StopSequence | StopReason::Other { .. } => {
                    // A steer that arrived as the model finished continues the turn.
                    if self.deliver_steers().await? == 0 {
                        return self.end(TurnOutcome::Done).await;
                    }
                }
                StopReason::MaxTokens => {
                    continuations += 1;
                    if continuations > self.options.max_continuations {
                        let message = "the model's responses kept hitting the output token \
                                           limit"
                            .to_string();
                        return self.end(TurnOutcome::Failed { message }).await;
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
                    return self.end(TurnOutcome::Failed { message }).await;
                }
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
                        match self.back_off(attempt, &e, since).await {
                            Waited::Done(()) => continue,
                            Waited::Interrupted => {
                                return Ok(Responded::Interrupted { calls: Vec::new() });
                            }
                            Waited::Paused => return Ok(Responded::Paused),
                        }
                    }
                    return Ok(Responded::Failed(e.message));
                }
            };

            let started = self
                .append(SessionEvent::ResponseStarted {
                    model: choice.name.clone(),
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
                match self.back_off(attempt, &error, since).await {
                    Waited::Done(()) => continue,
                    Waited::Interrupted => return Ok(Responded::Interrupted { calls: Vec::new() }),
                    Waited::Paused => return Ok(Responded::Paused),
                }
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

    /// Waits before a retry.
    pub(super) async fn back_off(&self, attempt: u32, error: &LlmError, since: u64) -> Waited<()> {
        let delay = error
            .retry_after
            .unwrap_or_else(|| self.options.retry_base * 2u32.saturating_pow(attempt - 1));
        let retry_at = now_ms() + i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
        debug!(session = %self.session, attempt, ?delay, error = %error, "retrying model request");
        self.live
            .retrying(attempt, self.options.max_retries, retry_at, &error.message);
        let mut interrupt = self.control.interrupt.subscribe();
        let mut pause = self.pause.clone();
        tokio::select! {
            () = tokio::time::sleep(delay) => Waited::Done(()),
            () = interrupted(&mut interrupt, since) => Waited::Interrupted,
            () = paused(&mut pause) => Waited::Paused,
        }
    }

    /// Checks each of a response's tool calls (asking a person when needed, one prompt at
    /// a time, in order), then runs the allowed ones in parallel and records every result.
    /// `prior` is what a batch paused by a restart had already settled.
    async fn run_tools(
        &self,
        blocks: &[Block],
        ctx: &ToolContext,
        since: u64,
        prior: &Prior,
    ) -> Result<ToolsEnd, StoreError> {
        let working_dir = ctx.working_dir.display().to_string();
        let info = self.info().await?;
        let mut approved = Vec::new();
        let mut stopped = false;
        let calls = blocks.iter().filter_map(|b| match b {
            Block::ToolUse {
                id,
                name,
                input,
                complete,
                ..
            } if !prior.done.contains(id) => Some((id, name, input, *complete)),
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
            let call = ctx.for_call(id);
            if prior.allowed.contains(id) || (prior.resumed && tool.started(&call).await) {
                approved.push((id.clone(), tool, input.clone()));
                continue;
            }
            let access = tool.access(input, &call);
            let asked = if let Access::Question(questions) = &access {
                match (prior.answered.get(id), &prior.question) {
                    (Some(answers), _) => Waited::Done(QuestionReply::Answered {
                        answers: answers.clone(),
                    }),
                    (None, Some((prompt, call))) if call == id => {
                        let (tx, rx) = oneshot::channel();
                        self.control
                            .questions
                            .lock()
                            .expect("control poisoned")
                            .insert(*prompt, tx);
                        self.wait_for_reply(*prompt, rx, since).await?
                    }
                    _ => {
                        let questions = match questions {
                            Ok(questions) => questions.clone(),
                            Err(message) => {
                                self.tool_result(id.clone(), ToolOutput::error(message.clone()))
                                    .await?;
                                continue;
                            }
                        };
                        let decision = self.gate.check(&info, name, &access).await;
                        if let Decision::Deny { reason } = decision {
                            let output = ToolOutput::error(format!("Permission denied: {reason}."));
                            self.tool_result(id.clone(), output).await?;
                            continue;
                        }
                        self.ask_questions(id.clone(), questions, since).await?
                    }
                }
                .map(Reply::Question)
            } else {
                match &prior.prompt {
                    Some((prompt, call)) if call == id => self.answer(*prompt, since).await?,
                    _ => match self.gate.check(&info, name, &access).await {
                        Decision::Allow => {
                            approved.push((id.clone(), tool, input.clone()));
                            continue;
                        }
                        Decision::Deny { reason } => {
                            let output = ToolOutput::error(format!("Permission denied: {reason}."));
                            self.tool_result(id.clone(), output).await?;
                            continue;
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
                            self.ask(prompt, since).await?
                        }
                        Decision::Review { reason } => {
                            let prompt = Prompt {
                                tool_use_id: id.clone(),
                                tool: name.clone(),
                                detail: access.detail(input),
                                reason,
                                suggestions: Vec::new(),
                            };
                            match self.review(&info, &prompt, input, since).await? {
                                Reviewed::Allowed => {
                                    approved.push((id.clone(), tool, input.clone()));
                                    continue;
                                }
                                Reviewed::Blocked(message) => {
                                    self.tool_result(id.clone(), ToolOutput::error(message))
                                        .await?;
                                    continue;
                                }
                                Reviewed::Unwatched => {
                                    let output = ToolOutput::error(format!("{UNWATCHED} {STOP}"));
                                    self.tool_result(id.clone(), output).await?;
                                    stopped = true;
                                    continue;
                                }
                                Reviewed::Interrupted => Waited::Interrupted,
                                Reviewed::Ask => self.ask(prompt, since).await?,
                            }
                        }
                    },
                }
                .map(Reply::Permission)
            };
            match asked {
                Waited::Interrupted => {
                    // Nothing in this batch runs.
                    let pending = std::iter::once(id.clone())
                        .chain(unchecked)
                        .chain(approved.into_iter().map(|(id, ..)| id));
                    for id in pending {
                        self.interrupted_result(id).await?;
                    }
                    return Ok(ToolsEnd::Interrupted);
                }
                Waited::Paused => return Ok(ToolsEnd::Paused),
                Waited::Done(Reply::Question(QuestionReply::Answered { answers })) => {
                    let mut input = input.clone();
                    input[ANSWERS] = json!(answers);
                    approved.push((id.clone(), tool, input));
                }
                Waited::Done(Reply::Question(QuestionReply::Declined)) => {
                    let output = ToolOutput::error(format!("{NOT_ANSWERED} {STOP}"));
                    self.tool_result(id.clone(), output).await?;
                    stopped = true;
                }
                Waited::Done(Reply::Permission(Answer::Allow { remember })) => {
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
                Waited::Done(Reply::Permission(Answer::Deny {
                    message: Some(message),
                })) => {
                    let output = ToolOutput::error(format!("{DECLINED} They said: {message}"));
                    self.tool_result(id.clone(), output).await?;
                }
                Waited::Done(Reply::Permission(Answer::Deny { message: None })) => {
                    let output = ToolOutput::error(format!("{DECLINED} {STOP}"));
                    self.tool_result(id.clone(), output).await?;
                    stopped = true;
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
    /// calls still running are stopped and get an "interrupted" result. On a restart's
    /// pause, calls that outlive restarts are left for the next daemon; the rest finish.
    async fn run_approved(
        &self,
        approved: Vec<(String, Arc<dyn Tool>, Value)>,
        ctx: &ToolContext,
        since: u64,
    ) -> Result<ToolsEnd, StoreError> {
        let mut running = JoinSet::new();
        let mut calls = HashMap::new();
        for (id, tool, input) in approved {
            let call = ctx.for_call(&id);
            let running_tool = Arc::clone(&tool);
            let run = call.clone();
            let handle = running.spawn(async move { running_tool.run(input, run).await });
            calls.insert(handle.id(), (id, tool, call, handle));
        }
        let mut interrupt = self.control.interrupt.subscribe();
        let mut pause = self.pause.clone();
        let mut left_running = false;
        loop {
            let joined = tokio::select! {
                joined = running.join_next_with_id() => joined,
                () = interrupted(&mut interrupt, since) => {
                    // Dropping the futures stops the tools.
                    running.abort_all();
                    for (id, tool, call, _) in calls.into_values() {
                        self.tool_result(id, tool.interrupted(&call)).await?;
                    }
                    return Ok(ToolsEnd::Interrupted);
                }
                () = paused(&mut pause), if !left_running => {
                    left_running = true;
                    calls.retain(|_, (_, tool, _, handle)| {
                        let leave = tool.outlives_restart();
                        if leave {
                            handle.abort();
                        }
                        !leave
                    });
                    continue;
                }
            };
            let (task, output) = match joined {
                None if left_running => return Ok(ToolsEnd::Paused),
                None => return Ok(ToolsEnd::Continue),
                Some(Ok((task, output))) => (task, output),
                Some(Err(e)) => (
                    e.id(),
                    ToolOutput::error(format!("The tool failed unexpectedly: {e}")),
                ),
            };
            if let Some((id, tool, _, _)) = calls.remove(&task) {
                let output = match tool.result_limit() {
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
                "The output was too large to show ({} KB), so it was saved to {}. Read it in \
                 pieces with Read's `offset` and `limit`, or search it with Grep.\n\n\
                 The first 2 KB:\n{}\n…",
                text.len() / 1024,
                path.display(),
                &text[..cut]
            ))],
            is_error: output.is_error,
        }
    }

    /// Asks a person about a call and waits for the answer.
    async fn ask(&self, prompt: Prompt, since: u64) -> Result<Waited<Answer>, StoreError> {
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

        self.wait_for_answer(id, rx, since).await
    }

    /// Has auto mode's reviewer decide a call and records its verdict; after repeated
    /// blocks, a person decides instead.
    async fn review(
        &self,
        info: &SessionInfo,
        prompt: &Prompt,
        input: &Value,
        since: u64,
    ) -> Result<Reviewed, StoreError> {
        let events: Vec<SessionEvent> = self.events().await?.into_iter().map(|r| r.event).collect();
        if review::too_many_blocks(&events) {
            return Ok(if self.live.watched() {
                Reviewed::Ask
            } else {
                Reviewed::Unwatched
            });
        }

        let call = review::Call {
            tool: &prompt.tool,
            input,
            reason: &prompt.reason,
        };
        let mut interrupt = self.control.interrupt.subscribe();
        let review = tokio::select! {
            review = self.reviewer.review(info, &events, call) => review,
            () = interrupted(&mut interrupt, since) => return Ok(Reviewed::Interrupted),
        };
        self.append(SessionEvent::PermissionReviewed {
            tool_use_id: prompt.tool_use_id.clone(),
            tool: prompt.tool.clone(),
            detail: prompt.detail.clone(),
            verdict: review.verdict.clone(),
            model: review.model,
        })
        .await?;

        Ok(match review.verdict {
            Verdict::Allow { .. } => Reviewed::Allowed,
            Verdict::Deny { reason, .. } => Reviewed::Blocked(format!(
                "Blocked by auto mode's reviewer: {reason} {BLOCKED}"
            )),
            Verdict::Failed { message } => Reviewed::Blocked(format!(
                "Auto mode's reviewer couldn't review this call ({message}), so it wasn't run. \
                 This isn't a judgment of the call: you may try it once more, or ask the user."
            )),
        })
    }

    /// Asks a person the questions of call `tool_use_id` and waits for the reply.
    async fn ask_questions(
        &self,
        tool_use_id: String,
        questions: Vec<Question>,
        since: u64,
    ) -> Result<Waited<QuestionReply>, StoreError> {
        let id = Uuid::now_v7();
        let (tx, rx) = oneshot::channel();
        // Registered before the questions are visible, so no reply can arrive unheard.
        self.control
            .questions
            .lock()
            .expect("control poisoned")
            .insert(id, tx);
        self.append(SessionEvent::QuestionAsked {
            id,
            tool_use_id,
            questions,
        })
        .await?;

        self.wait_for_reply(id, rx, since).await
    }

    async fn wait_for_reply(
        &self,
        id: PromptId,
        rx: oneshot::Receiver<QuestionReply>,
        since: u64,
    ) -> Result<Waited<QuestionReply>, StoreError> {
        let mut interrupt = self.control.interrupt.subscribe();
        let mut pause = self.pause.clone();
        let waited = tokio::select! {
            reply = rx => reply.map_or(Waited::Interrupted, Waited::Done),
            () = interrupted(&mut interrupt, since) => Waited::Interrupted,
            () = paused(&mut pause) => Waited::Paused,
        };
        let Waited::Done(reply) = waited else {
            self.control
                .questions
                .lock()
                .expect("control poisoned")
                .remove(&id);
            return Ok(waited);
        };
        self.append(SessionEvent::QuestionAnswered {
            id,
            reply: reply.clone(),
        })
        .await?;

        Ok(Waited::Done(reply))
    }

    /// Waits for the answer to prompt `id`, already recorded as requested (by a daemon
    /// before a restart).
    async fn answer(&self, id: PromptId, since: u64) -> Result<Waited<Answer>, StoreError> {
        let (tx, rx) = oneshot::channel();
        self.control
            .prompts
            .lock()
            .expect("control poisoned")
            .insert(id, tx);

        self.wait_for_answer(id, rx, since).await
    }

    async fn wait_for_answer(
        &self,
        id: PromptId,
        rx: oneshot::Receiver<Answer>,
        since: u64,
    ) -> Result<Waited<Answer>, StoreError> {
        let mut interrupt = self.control.interrupt.subscribe();
        let mut pause = self.pause.clone();
        let waited = tokio::select! {
            answer = rx => answer.map_or(Waited::Interrupted, Waited::Done),
            () = interrupted(&mut interrupt, since) => Waited::Interrupted,
            () = paused(&mut pause) => Waited::Paused,
        };
        let Waited::Done(answer) = waited else {
            self.control
                .prompts
                .lock()
                .expect("control poisoned")
                .remove(&id);
            return Ok(waited);
        };
        self.append(SessionEvent::PermissionAnswered {
            id,
            answer: answer.clone(),
        })
        .await?;

        Ok(Waited::Done(answer))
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

    async fn end(&self, outcome: TurnOutcome) -> Result<End, StoreError> {
        let end = match outcome {
            TurnOutcome::Done => End::Done,
            TurnOutcome::Interrupted => End::Interrupted,
            TurnOutcome::Failed { .. } => End::Failed,
        };
        self.append(SessionEvent::TurnEnded { outcome }).await?;

        Ok(end)
    }

    fn interrupted(&self, since: u64) -> bool {
        *self.control.interrupt.borrow() != since
    }

    fn paused(&self) -> bool {
        *self.pause.borrow()
    }

    /// Reads the attachments `messages` refer to that `loaded` doesn't hold yet. A turn keeps
    /// what it loaded, so each round of tool calls reads only new attachments.
    pub(super) async fn load_attachments(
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
    pub(super) async fn append(&self, event: SessionEvent) -> Result<u64, StoreError> {
        let session = self.session;
        let written = self
            .store
            .write(move |w| w.sessions().append(session, event))
            .await?;
        Ok(written.record.map_or(written.session.last_seq, |r| r.seq))
    }

    /// Records what changed in the session's context since the model was last told.
    async fn update_context(&self) -> Result<(), StoreError> {
        let session = self.session;
        let (info, events) = self
            .store
            .read(move |r| {
                let info = r
                    .sessions()
                    .get(session)?
                    .ok_or(StoreError::NotFound(session))?;
                Ok((info, r.sessions().log(session)?))
            })
            .await?;
        let now = self.context.state(&info).await;
        let told = context::told(events.iter().map(|r| &r.event));
        if let Some(event) = context::update(&told, &now) {
            self.append(event).await?;
        }

        Ok(())
    }

    pub(super) async fn events(&self) -> Result<Vec<EventRecord>, StoreError> {
        let session = self.session;

        self.store.read(move |r| r.sessions().log(session)).await
    }
}

/// Resolves once the interrupt counter differs from `since`.
pub(super) async fn interrupted(rx: &mut watch::Receiver<u64>, since: u64) {
    loop {
        if *rx.borrow_and_update() != since {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Resolves once a restart asks runners to pause.
async fn paused(rx: &mut watch::Receiver<bool>) {
    // The sender lives in `Agents`, which outlives every runner.
    let _ = rx.wait_for(|paused| *paused).await;
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
