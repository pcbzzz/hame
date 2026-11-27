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

use harness_llm::{BlockKind, Event, LlmError, Request};
use harness_proto::conversation::{Block, StopReason};
use harness_proto::session::{
    AbortReason, EventRecord, InputId, InputMode, LiveKind, LiveTool, SessionEvent, SessionId,
    TurnOutcome,
};
use harness_store::{Store, StoreError};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::{debug, warn};

use super::history::{self, INTERRUPTED_TOOL};
use super::live::Live;
use super::models::{ModelChoice, ModelSource};
use super::tools::{ToolContext, ToolOutput, Tools};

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
}

impl Control {
    pub(crate) fn new() -> Self {
        Self {
            interrupt: watch::channel(0).0,
            wakes: AtomicU64::new(0),
            now: Mutex::new(None),
        }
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

/// How a turn ended, for deciding what to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Done,
    Interrupted,
    Failed,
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
    pub store: Store,
    pub models: Arc<dyn ModelSource>,
    pub tools: Tools,
    pub live: Arc<Live>,
    pub control: Arc<Control>,
    pub options: LoopOptions,
    /// The wake count when the runner last decided what to do.
    pub seen_wakes: u64,
}

impl Runner {
    /// Runs turns while there are messages to deliver. Returns when the inbox is empty, or
    /// after an interrupted or failed turn (waiting messages then wait for the next send).
    pub(crate) async fn drain(&mut self) {
        loop {
            self.seen_wakes = self.control.wakes();
            let next = match self.control.take_now() {
                Some(id) => Some(id),
                None => match self.store.inbox(self.session).await {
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
        let since = *self.control.interrupt.borrow();
        let working_dir = self
            .store
            .session(self.session)
            .await?
            .and_then(|s| s.working_dir)
            .unwrap_or_default();
        let choice = self.models.choose(&working_dir).await;
        let (model, reasoning) = match &choice {
            Ok(c) => (c.model.clone(), c.reasoning.clone()),
            Err(_) => (String::new(), None),
        };
        match self.store.deliver(self.session, first).await {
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
        loop {
            if self.interrupted(since) {
                return self.end(End::Interrupted, None).await;
            }
            let request = Request {
                model: choice.model.clone(),
                system: None,
                messages: history::messages(self.events().await?.iter().map(|r| &r.event)),
                tools: self.tools.defs(),
                reasoning: choice.reasoning.clone(),
                max_tokens: choice.max_tokens,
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
                    StopReason::ToolUse => {
                        if !self.run_tools(&blocks, &ctx, since).await? {
                            return self.end(End::Interrupted, None).await;
                        }
                        self.deliver_steers().await?;
                    }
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
        'attempts: loop {
            let started = tokio::select! {
                started = choice.provider.stream(request) => started,
                () = interrupted(&mut interrupt, since) => {
                    return Ok(Responded::Interrupted { calls: Vec::new() });
                }
            };
            let mut stream = match started {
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
            let mut blocks = Vec::new();
            loop {
                let event = tokio::select! {
                    event = stream.recv() => event,
                    () = interrupted(&mut interrupt, since) => {
                        // Dropping the stream cancels the request.
                        drop(stream);
                        return self.abort_interrupted(blocks).await;
                    }
                };
                let error = match event {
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
                        continue;
                    }
                    Some(Ok(
                        Event::TextDelta { index, text }
                        | Event::ReasoningDelta { index, text }
                        | Event::ToolInputDelta {
                            index,
                            partial_json: text,
                        },
                    )) => {
                        self.live.delta(index, &text);
                        continue;
                    }
                    Some(Ok(Event::BlockStop { index, block })) => {
                        self.append(SessionEvent::BlockCompleted {
                            index,
                            block: block.clone(),
                        })
                        .await?;
                        self.live.block_done(index);
                        blocks.push(block);
                        continue;
                    }
                    Some(Ok(Event::Done(completion))) => {
                        self.append(SessionEvent::ResponseCompleted {
                            stop: completion.stop.clone(),
                            usage: completion.usage,
                        })
                        .await?;
                        self.live.response_ended();
                        return Ok(Responded::Completed {
                            stop: completion.stop,
                            blocks,
                        });
                    }
                    Some(Ok(Event::MessageStart { .. } | Event::Usage(_))) => continue,
                    Some(Err(e)) => e,
                    None => LlmError::new(
                        harness_llm::ErrorKind::Network,
                        "the response stream ended early",
                    ),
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
                    continue 'attempts;
                }
                return Ok(Responded::Failed(error.message));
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
        let retry_at = harness_now_ms() + i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
        debug!(session = %self.session, attempt, ?delay, error = %error, "retrying model request");
        self.live
            .retrying(attempt, self.options.max_retries, retry_at, &error.message);
        let mut interrupt = self.control.interrupt.subscribe();
        tokio::select! {
            () = tokio::time::sleep(delay) => true,
            () = interrupted(&mut interrupt, since) => false,
        }
    }

    /// Runs a response's tool calls in parallel and records each result. Returns false if
    /// interrupted, after recording an "interrupted" result for each call still running.
    async fn run_tools(
        &self,
        blocks: &[Block],
        ctx: &ToolContext,
        since: u64,
    ) -> Result<bool, StoreError> {
        let mut running = JoinSet::new();
        let mut calls = HashMap::new();
        for block in blocks {
            let Block::ToolUse {
                id,
                name,
                input,
                complete,
                ..
            } = block
            else {
                continue;
            };
            let output = match (self.tools.get(name), complete) {
                (_, false) => ToolOutput::error("The tool input was incomplete, so it wasn't run."),
                (None, true) => ToolOutput::error(format!("There's no tool named `{name}`.")),
                (Some(tool), true) => {
                    let (input, ctx): (Value, _) = (input.clone(), ctx.clone());
                    let handle = running.spawn(async move { tool.run(input, ctx).await });
                    calls.insert(handle.id(), id.clone());
                    continue;
                }
            };
            self.tool_result(id.clone(), output).await?;
        }

        let mut interrupt = self.control.interrupt.subscribe();
        let mut pending: HashSet<String> = calls.values().cloned().collect();
        loop {
            let joined = tokio::select! {
                joined = running.join_next_with_id() => joined,
                () = interrupted(&mut interrupt, since) => {
                    // Dropping the futures stops the tools.
                    running.abort_all();
                    for id in pending {
                        self.interrupted_result(id).await?;
                    }
                    return Ok(false);
                }
            };
            let (task, output) = match joined {
                None => return Ok(true),
                Some(Ok((task, output))) => (task, output),
                Some(Err(e)) => (
                    e.id(),
                    ToolOutput::error(format!("The tool failed unexpectedly: {e}")),
                ),
            };
            if let Some(id) = calls.remove(&task) {
                pending.remove(&id);
                self.tool_result(id, output).await?;
            }
        }
    }

    /// Delivers every waiting steer, in order. Returns how many were delivered.
    async fn deliver_steers(&self) -> Result<usize, StoreError> {
        let mut delivered = 0;
        for item in self.store.inbox(self.session).await? {
            if item.mode != InputMode::Steer {
                continue;
            }
            match self.store.deliver(self.session, item.id).await {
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

    /// Appends an event and returns its `seq`.
    async fn append(&self, event: SessionEvent) -> Result<u64, StoreError> {
        let written = self.store.append(self.session, event).await?;
        Ok(written.record.map_or(written.session.last_seq, |r| r.seq))
    }

    async fn events(&self) -> Result<Vec<EventRecord>, StoreError> {
        all_events(&self.store, self.session).await
    }
}

/// Every stored event of a session, oldest first.
pub(crate) async fn all_events(
    store: &Store,
    session: SessionId,
) -> Result<Vec<EventRecord>, StoreError> {
    const PAGE: usize = 1000;
    let mut events = Vec::new();
    loop {
        let after = events.last().map_or(0, |r: &EventRecord| r.seq);
        let page = store.events_after(session, after, PAGE).await?;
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

fn harness_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
