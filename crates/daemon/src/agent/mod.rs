//! The agent loop: one runner per active session, started when a message arrives and
//! stopped once there's nothing left to do (docs/architecture/agent-loop.md).

pub(crate) mod gate;
mod history;
mod live;
pub(crate) mod models;
mod runner;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use hame_proto::control::session::{
    AbortReason, Answer, InboxItem, InputId, InputMode, PromptId, SendMode, SessionEvent,
    SessionId, SessionState, TurnOutcome,
};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_store::{Blobs, Store, StoreError};
use tracing::info;
use uuid::Uuid;

use crate::tools::Tools;
use gate::Gate;
pub(crate) use live::Live;
use models::ModelSource;
pub(crate) use runner::LoopOptions;
use runner::{Control, Runner};

/// Runs every session's turns.
pub(crate) struct Agents {
    store: Arc<Store>,
    models: Arc<dyn ModelSource>,
    tools: Tools,
    gate: Arc<dyn Gate>,
    options: LoopOptions,
    /// Large tool results are saved under here, one folder per session.
    results_root: std::path::PathBuf,
    /// Attachments, read into each model request that refers to them.
    blobs: Blobs,
    sessions: Mutex<HashMap<SessionId, Slot>>,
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
}

impl Slot {
    fn new() -> Self {
        Self {
            live: Arc::new(Live::new()),
            control: Arc::new(Control::new()),
            running: false,
        }
    }
}

impl Agents {
    pub(crate) fn new(
        store: Arc<Store>,
        models: Arc<dyn ModelSource>,
        tools: Tools,
        gate: Arc<dyn Gate>,
        options: LoopOptions,
        results_root: std::path::PathBuf,
        blobs: Blobs,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            models,
            tools,
            gate,
            options,
            results_root,
            blobs,
            sessions: Mutex::new(HashMap::new()),
        })
    }

    /// Adds a message to a session's inbox and starts its runner if it's idle. A message
    /// sent "now" interrupts the running turn and is delivered next.
    pub(crate) async fn send(
        self: &Arc<Self>,
        session: SessionId,
        text: String,
        mode: SendMode,
    ) -> Result<InputId, ErrorBody> {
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
        let id = Uuid::now_v7();
        let item = InboxItem {
            id,
            text,
            mode: match mode {
                SendMode::Steer => InputMode::Steer,
                SendMode::Queue | SendMode::Now => InputMode::Queue,
            },
        };
        self.store
            .write(move |w| {
                w.sessions()
                    .append(session, SessionEvent::InputAdded { item })
            })
            .await
            .map_err(ErrorBody::from)?;
        let control = self.control(session);
        if mode == SendMode::Now {
            control.send_now(id);
        }
        self.wake(session);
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
    fn wake(self: &Arc<Self>, session: SessionId) {
        let mut slots = self.slots();
        let slot = slots.entry(session).or_insert_with(Slot::new);
        slot.control.wake();
        if slot.running {
            return;
        }
        slot.running = true;
        let runner = Runner {
            session,
            store: self.store.clone(),
            models: Arc::clone(&self.models),
            tools: self.tools.clone(),
            live: Arc::clone(&slot.live),
            control: Arc::clone(&slot.control),
            gate: Arc::clone(&self.gate),
            options: self.options,
            results_dir: self.results_root.join(session.to_string()),
            blobs: self.blobs.clone(),
            seen_wakes: 0,
        };
        let agents = Arc::clone(self);
        tokio::spawn(agents.run(runner));
    }

    async fn run(self: Arc<Self>, mut runner: Runner) {
        loop {
            runner.drain().await;
            // Stop only if no message arrived since the runner last looked; the check and
            // the stop happen under the lock `wake` takes, so no wake is lost.
            let mut slots = self.slots();
            let slot = slots.get_mut(&runner.session).expect("slot exists");
            if slot.control.wakes() != runner.seen_wakes {
                continue;
            }
            slot.running = false;
            return;
        }
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Slot>> {
        self.sessions.lock().expect("agent sessions poisoned")
    }

    /// Finishes turns a stopped daemon left running (D73): the open response is marked
    /// aborted, unfinished tool calls get an "interrupted" result, and the turn ends as
    /// interrupted. Waiting messages stay in the inbox.
    pub(crate) async fn recover(&self) -> Result<(), StoreError> {
        for info in self.store.read(move |r| r.sessions().list(true)).await? {
            if !matches!(
                info.state,
                SessionState::Running | SessionState::WaitingForApproval
            ) {
                continue;
            }
            let events = runner::all_events(&self.store, info.id).await?;
            let open = history::unfinished(events.iter().map(|r| &r.event));
            if open.response {
                self.store
                    .write(move |w| {
                        w.sessions().append(
                            info.id,
                            SessionEvent::ResponseAborted {
                                reason: AbortReason::Restart,
                            },
                        )
                    })
                    .await?;
            }
            for id in open.tool_calls {
                self.store
                    .write(move |w| {
                        w.sessions().append(
                            info.id,
                            SessionEvent::ToolResult {
                                tool_use_id: id,
                                content: vec![hame_proto::conversation::Block::text(
                                    history::INTERRUPTED_TOOL,
                                )],
                                is_error: true,
                            },
                        )
                    })
                    .await?;
            }
            self.store
                .write(move |w| {
                    w.sessions().append(
                        info.id,
                        SessionEvent::TurnEnded {
                            outcome: TurnOutcome::Interrupted,
                        },
                    )
                })
                .await?;
            info!(session = %info.id, "ended a turn the last daemon left running");
        }
        Ok(())
    }
}

fn not_found(session: SessionId) -> ErrorBody {
    ErrorBody::new(ErrorCode::NotFound, format!("session {session} not found"))
}
