//! The agent loop: one runner per active session, started when a message arrives and
//! stopped once there's nothing left to do (docs/architecture/agent-loop.md).

mod compaction;
pub(crate) mod context;
pub(crate) mod gate;
mod history;
mod live;
pub(crate) mod models;
pub(crate) mod review;
mod runner;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hame_platform::fs::PrivatePath;
use hame_platform::paths::Paths;
use hame_proto::control::session::{
    AbortReason, Answer, InboxItem, InputId, InputKind, InputMode, PromptId, QuestionReply,
    SendMode, SessionEvent, SessionId, SessionState, TurnOutcome,
};
use hame_proto::conversation::{Attachment, Block};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_store::{Blobs, Store, StoreError};
use tokio::sync::watch;
use tracing::{info, warn};
use uuid::Uuid;

use crate::tools::{INTERRUPTED_TOOL, Tools};
use context::ContextSource;
use gate::Gate;
pub(crate) use live::{Live, Sent};
use models::ModelSource;
use review::Reviewer;
pub(crate) use runner::LoopOptions;
use runner::{Control, Runner};

/// Runs every session's turns.
pub(crate) struct Agents {
    store: Arc<Store>,
    models: Arc<dyn ModelSource>,
    tools: Tools,
    gate: Arc<dyn Gate>,
    reviewer: Arc<dyn Reviewer>,
    context: Arc<dyn ContextSource>,
    options: LoopOptions,
    /// Large tool results are saved under here, one folder per session.
    results_root: PathBuf,
    /// Attachments, read into each model request that refers to them.
    blobs: Blobs,
    sessions: Mutex<HashMap<SessionId, Slot>>,

    /// Set by a restart: runners stop at their next safe point, and none start.
    pause: watch::Sender<bool>,
    /// How many runners are going.
    running: watch::Sender<usize>,
    /// Where a restart lists the sessions the next daemon continues.
    paused_file: PathBuf,
}

impl std::fmt::Debug for Agents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agents").finish_non_exhaustive()
    }
}

/// A session's live output and controls. Kept for the daemon's lifetime once used, so
/// subscribers and runners always share the same ones.
struct Slot {
    live: Arc<Live>,
    control: Arc<Control>,
    /// Whether a runner task is going.
    running: bool,
    /// Stopped at a safe point by a restart.
    paused: bool,
}

impl Slot {
    fn new() -> Self {
        Self {
            live: Arc::new(Live::new()),
            control: Arc::new(Control::new()),
            running: false,
            paused: false,
        }
    }
}

/// What a turn calls out to: the model, the tools, the permission check, auto mode's
/// reviewer and the context.
pub(crate) struct Services {
    pub models: Arc<dyn ModelSource>,
    pub tools: Tools,
    pub gate: Arc<dyn Gate>,
    pub reviewer: Arc<dyn Reviewer>,
    pub context: Arc<dyn ContextSource>,
}

impl Agents {
    pub(crate) fn new(
        store: Arc<Store>,
        services: Services,
        options: LoopOptions,
        paths: &Paths,
        blobs: Blobs,
    ) -> Arc<Self> {
        let Services {
            models,
            tools,
            gate,
            reviewer,
            context,
        } = services;

        Arc::new(Self {
            store,
            models,
            tools,
            gate,
            reviewer,
            context,
            options,
            results_root: paths.results(),
            blobs,
            sessions: Mutex::new(HashMap::new()),
            pause: watch::channel(false).0,
            running: watch::channel(0).0,
            paused_file: paths.paused_sessions(),
        })
    }

    /// Adds a message to a session's inbox and starts its runner if it's idle. A message
    /// sent "now" interrupts the running turn and is delivered next.
    pub(crate) async fn send(
        self: &Arc<Self>,
        session: SessionId,
        text: String,
        attachments: Vec<Attachment>,
        mode: SendMode,
    ) -> Result<InputId, ErrorBody> {
        let item = InboxItem {
            id: Uuid::now_v7(),
            text,
            attachments,
            mode: match mode {
                SendMode::Steer => InputMode::Steer,
                SendMode::Queue | SendMode::Now => InputMode::Queue,
            },
            kind: InputKind::Message,
        };
        let id = self.add(session, item).await?;
        if mode == SendMode::Now {
            self.control(session).send_now(id);
        }
        self.wake(session);

        Ok(id)
    }

    /// Queues a compaction of the session's conversation, which runs once the turn
    /// running ends.
    pub(crate) async fn compact(
        self: &Arc<Self>,
        session: SessionId,
    ) -> Result<InputId, ErrorBody> {
        let item = InboxItem {
            id: Uuid::now_v7(),
            text: String::new(),
            attachments: Vec::new(),
            mode: InputMode::Queue,
            kind: InputKind::Compact,
        };
        let id = self.add(session, item).await?;
        self.wake(session);

        Ok(id)
    }

    /// Adds an item to an unarchived session's inbox.
    async fn add(&self, session: SessionId, item: InboxItem) -> Result<InputId, ErrorBody> {
        let info = self
            .store
            .read(move |r| r.sessions().get(session))
            .await
            .map_err(ErrorBody::from)?
            .ok_or_else(|| not_found(session))?;
        if info.archived {
            return Err(ErrorBody::new(
                ErrorCode::InvalidParams,
                "the session is archived; unarchive it first",
            ));
        }
        let id = item.id;
        self.store
            .write(move |w| {
                w.sessions()
                    .append(session, SessionEvent::InputAdded { item })
            })
            .await
            .map_err(ErrorBody::from)?;

        Ok(id)
    }

    /// Stops the session's running turn, if any. Waiting messages stay in the inbox.
    pub(crate) fn interrupt(&self, session: SessionId) {
        self.control(session).interrupt();
    }

    /// Answers a permission prompt. The first answer wins; later ones, and answers to
    /// prompts that are gone (the turn was interrupted), are refused.
    pub(crate) fn answer(
        &self,
        session: SessionId,
        id: PromptId,
        answer: Answer,
    ) -> Result<(), ErrorBody> {
        if self.control(session).answer(id, answer) {
            Ok(())
        } else {
            Err(ErrorBody::new(
                ErrorCode::InvalidParams,
                format!("prompt {id} is no longer waiting for an answer"),
            ))
        }
    }

    /// Replies to the agent's questions. The first reply wins; later ones, and replies to
    /// questions that are gone (the turn was interrupted), are refused.
    pub(crate) fn reply(
        &self,
        session: SessionId,
        id: PromptId,
        reply: QuestionReply,
    ) -> Result<(), ErrorBody> {
        if self.control(session).reply(id, reply) {
            Ok(())
        } else {
            Err(ErrorBody::new(
                ErrorCode::InvalidParams,
                format!("question {id} is no longer waiting for a reply"),
            ))
        }
    }

    /// The session's live output.
    pub(crate) fn live(&self, session: SessionId) -> Arc<Live> {
        Arc::clone(&self.slots().entry(session).or_insert_with(Slot::new).live)
    }

    fn control(&self, session: SessionId) -> Arc<Control> {
        Arc::clone(
            &self
                .slots()
                .entry(session)
                .or_insert_with(Slot::new)
                .control,
        )
    }

    /// Starts the session's runner unless one is going; a going one notices the wake.
    /// During a restart nothing starts: the next daemon delivers the message.
    pub(crate) fn wake(self: &Arc<Self>, session: SessionId) {
        let mut slots = self.slots();
        let slot = slots.entry(session).or_insert_with(Slot::new);
        slot.control.wake();
        if slot.running || *self.pause.borrow() {
            return;
        }
        self.start(slot, session, false);
    }

    /// Starts a runner for `session`, continuing a turn a restart paused if `resume`.
    fn start(self: &Arc<Self>, slot: &mut Slot, session: SessionId, resume: bool) {
        slot.running = true;
        self.running.send_modify(|n| *n += 1);
        let runner = Runner {
            session,
            context: Arc::clone(&self.context),
            store: self.store.clone(),
            models: Arc::clone(&self.models),
            tools: self.tools.clone(),
            live: Arc::clone(&slot.live),
            control: Arc::clone(&slot.control),
            gate: Arc::clone(&self.gate),
            reviewer: Arc::clone(&self.reviewer),
            options: self.options,
            results_dir: self.results_root.join(session.to_string()),
            blobs: self.blobs.clone(),
            seen_wakes: 0,
            pause: self.pause.subscribe(),
        };
        let agents = Arc::clone(self);
        tokio::spawn(agents.run(runner, resume));
    }

    async fn run(self: Arc<Self>, mut runner: Runner, mut resume: bool) {
        loop {
            let paused = if std::mem::take(&mut resume) {
                runner.resume().await
            } else {
                runner.drain().await
            };
            // Stop only if no message arrived since the runner last looked; the check and
            // the stop happen under the lock `wake` takes, so no wake is lost.
            let mut slots = self.slots();
            let slot = slots.get_mut(&runner.session).expect("slot exists");
            if !paused && slot.control.wakes() != runner.seen_wakes {
                continue;
            }
            slot.running = false;
            slot.paused = paused;
            self.running.send_modify(|n| *n -= 1);
            return;
        }
    }

    /// Brings every session to a safe point for a restart and lists the paused ones for the
    /// next daemon. Nothing starts afterwards.
    pub(crate) async fn pause(&self) -> std::io::Result<()> {
        self.pause.send_replace(true);
        let _ = self.running.subscribe().wait_for(|n| *n == 0).await;
        let paused: Vec<SessionId> = self
            .slots()
            .iter()
            .filter(|(_, slot)| slot.paused)
            .map(|(id, _)| *id)
            .collect();

        let json = serde_json::to_vec(&paused).expect("session ids serialize");
        self.paused_file.write_private_atomic(&json)?;
        info!(sessions = paused.len(), "paused for a restart");

        Ok(())
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Slot>> {
        self.sessions.lock().expect("agent sessions poisoned")
    }

    /// Picks up after the last daemon (D73): sessions a restart paused continue as if it
    /// never stopped; turns a shutdown or crash left running end as interrupted (the open
    /// response is marked aborted and unfinished tool calls get an "interrupted" result),
    /// and their waiting messages wait for the next send. Messages sent to a session with
    /// no turn running as the last daemon stopped are delivered. Returns the sessions whose
    /// turns ended as interrupted.
    pub(crate) async fn recover(self: &Arc<Self>) -> Result<Vec<SessionId>, StoreError> {
        let paused = take_paused(&self.paused_file);

        let (interrupted, waiting) = {
            let paused = paused.clone();
            self.store
                .write(move |tx| {
                    let mut interrupted = Vec::new();
                    let mut waiting = Vec::new();
                    for info in tx.sessions().list(true)? {
                        if paused.contains(&info.id) {
                            continue;
                        }
                        if info.state == SessionState::Idle {
                            if tx.inbox().waiting(info.id)?.is_empty() {
                                continue;
                            }
                            // Messages left by an interrupted or failed turn wait for the
                            // next send.
                            let events = tx.sessions().log(info.id)?;
                            let last = events.iter().rev().find_map(|r| match &r.event {
                                SessionEvent::TurnEnded { outcome } => Some(outcome),
                                _ => None,
                            });
                            if matches!(last, None | Some(TurnOutcome::Done)) {
                                waiting.push(info.id);
                            }
                            continue;
                        }
                        if !matches!(
                            info.state,
                            SessionState::Running
                                | SessionState::WaitingForApproval
                                | SessionState::WaitingForAnswer
                        ) {
                            continue;
                        }

                        let events = tx.sessions().log(info.id)?;
                        let open = history::Unfinished::of(events.iter().map(|r| &r.event));
                        if open.response {
                            let reason = AbortReason::Restart;
                            tx.sessions()
                                .append(info.id, SessionEvent::ResponseAborted { reason })?;
                        }
                        for tool_use_id in open.tool_calls {
                            let result = SessionEvent::ToolResult {
                                tool_use_id,
                                content: vec![Block::text(INTERRUPTED_TOOL)],
                                is_error: true,
                            };
                            tx.sessions().append(info.id, result)?;
                        }
                        let outcome = TurnOutcome::Interrupted;
                        tx.sessions()
                            .append(info.id, SessionEvent::TurnEnded { outcome })?;
                        interrupted.push(info.id);
                    }

                    Ok((interrupted, waiting))
                })
                .await?
        };
        for session in &interrupted {
            info!(%session, "ended a turn the last daemon left running");
        }

        let mut slots = self.slots();
        for session in paused {
            info!(%session, "resuming a session paused by the restart");
            let slot = slots.entry(session).or_insert_with(Slot::new);
            self.start(slot, session, true);
        }
        for session in waiting {
            info!(%session, "delivering messages sent as the last daemon stopped");
            let slot = slots.entry(session).or_insert_with(Slot::new);
            self.start(slot, session, false);
        }

        Ok(interrupted)
    }
}

/// The sessions the last daemon paused for a restart, removing the list so a later start
/// doesn't resume them again. Empty after a shutdown or crash, which write none.
fn take_paused(path: &Path) -> HashSet<SessionId> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HashSet::new(),
        Err(e) => {
            warn!(path = %path.display(), error = %e, "can't read the paused sessions");
            return HashSet::new();
        }
    };
    if let Err(e) = std::fs::remove_file(path) {
        warn!(path = %path.display(), error = %e, "can't remove the paused sessions");
    }

    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        warn!(path = %path.display(), error = %e, "the paused sessions list is unreadable");
        HashSet::new()
    })
}

fn not_found(session: SessionId) -> ErrorBody {
    ErrorBody::new(ErrorCode::NotFound, format!("session {session} not found"))
}
