//! The single writer: one thread owns the only writing connection, so sequence numbers
//! are assigned in one place and are always gapless. Each write commits, then broadcasts
//! the new event to live subscribers, in `seq` order.

use std::ops::Deref;
use std::sync::Arc;

use harness_proto::control::session::{
    EventRecord, InboxItem, InputId, SessionEvent, SessionId, SessionInfo, SessionState,
    TurnOutcome,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::read::{Grant, SESSION_COLUMNS, Text, inbox_item_from_row, seq_param, session_from_row};
use crate::{StoreError, now_ms};

pub(crate) type Reply = oneshot::Sender<Result<Written, StoreError>>;

/// The session after a write, and the event that was appended (if any).
#[derive(Debug, Clone)]
pub struct Written {
    pub session: SessionInfo,
    pub record: Option<Arc<EventRecord>>,
}

#[derive(Debug)]
pub(crate) enum Command {
    CreateSession {
        title: Option<String>,
        working_dir: String,
        reply: Reply,
    },
    Append {
        session: SessionId,
        event: SessionEvent,
        reply: Reply,
    },
    /// Moves an inbox item into the conversation as `input.delivered`, with its current
    /// text and mode.
    Deliver {
        session: SessionId,
        id: InputId,
        reply: Reply,
    },
    Credential(crate::credentials::Command),
    /// Stores grants; replies when they're committed.
    Grant {
        grants: Vec<Grant>,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Project(crate::projects::Command),
}

/// The writer thread: the only writing connection, and where written events are broadcast.
pub(crate) struct Writer {
    pub(crate) conn: Connection,
    events: broadcast::Sender<Arc<EventRecord>>,
}

impl Writer {
    pub(crate) fn new(conn: Connection, events: broadcast::Sender<Arc<EventRecord>>) -> Self {
        Self { conn, events }
    }

    /// Runs until every `Store` handle (and so every sender) is dropped.
    pub(crate) fn run(mut self, mut commands: mpsc::Receiver<Command>) {
        while let Some(command) = commands.blocking_recv() {
            match command {
                Command::Credential(command) => self.credential(command),
                Command::Project(command) => self.project(command),
                Command::Grant { grants, reply } => {
                    let _ = reply.send(self.add_grants(&grants));
                }
                Command::CreateSession {
                    title,
                    working_dir,
                    reply,
                } => {
                    let written = self.create_session(title, working_dir);
                    self.reply(written, reply);
                }
                Command::Append {
                    session,
                    event,
                    reply,
                } => {
                    let written = self.append(session, event);
                    self.reply(written, reply);
                }
                Command::Deliver { session, id, reply } => {
                    let written = self.deliver(session, id);
                    self.reply(written, reply);
                }
            }
        }

        tracing::debug!("store writer stopped");
    }

    /// Broadcasts a written event to live subscribers, then answers its write.
    fn reply(&self, written: Result<Written, StoreError>, reply: Reply) {
        if let Ok(Written {
            record: Some(record),
            ..
        }) = &written
        {
            // No receivers is fine: nobody is subscribed right now.
            let _ = self.events.send(Arc::clone(record));
        }

        let _ = reply.send(written);
    }

    fn transaction(&mut self) -> Result<WriteTx<'_>, StoreError> {
        Ok(WriteTx(self.conn.transaction()?))
    }

    fn create_session(
        &mut self,
        title: Option<String>,
        working_dir: String,
    ) -> Result<Written, StoreError> {
        let id = Uuid::now_v7();
        let now = now_ms();
        let tx = self.transaction()?;
        tx.execute(
            "INSERT INTO sessions (id, title, working_dir, created_at, archived_at, last_seq)
             VALUES (?1, ?2, ?3, ?4, NULL, 0)",
            params![id.as_bytes().as_slice(), title, working_dir, now],
        )?;
        let event = SessionEvent::Created { title, working_dir };

        tx.commit_event(id, 1, now, event)
    }

    fn append(&mut self, id: SessionId, event: SessionEvent) -> Result<Written, StoreError> {
        let tx = self.transaction()?;
        let session = tx.session(id)?.ok_or(StoreError::NotFound(id))?;

        // Archiving an archived session (or unarchiving an active one) changes nothing, so
        // it appends nothing.
        let unchanged = matches!(
            (&event, session.archived),
            (SessionEvent::Archived, true) | (SessionEvent::Unarchived, false)
        );
        if unchanged {
            return Ok(Written {
                session,
                record: None,
            });
        }

        let now = now_ms();
        let seq = session.last_seq + 1;
        let id_bytes = id.as_bytes().as_slice();
        match &event {
            SessionEvent::Created { .. } => {
                return Err(StoreError::InvalidEvent(
                    "sessions are created with create_session, not appended".into(),
                ));
            }
            SessionEvent::Unknown => {
                return Err(StoreError::InvalidEvent(
                    "cannot store an unknown event".into(),
                ));
            }
            SessionEvent::Renamed { title } => {
                tx.execute(
                    "UPDATE sessions SET title = ?2 WHERE id = ?1",
                    params![id_bytes, title],
                )?;
            }
            SessionEvent::Archived => {
                tx.execute(
                    "UPDATE sessions SET archived_at = ?2 WHERE id = ?1",
                    params![id_bytes, now],
                )?;
            }
            SessionEvent::Unarchived => {
                tx.execute(
                    "UPDATE sessions SET archived_at = NULL WHERE id = ?1",
                    params![id_bytes],
                )?;
            }
            SessionEvent::InputAdded { item } => {
                tx.execute(
                    "INSERT INTO inbox (id, session, position, text, mode)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        item.id.as_bytes().as_slice(),
                        id_bytes,
                        seq_param(seq),
                        item.text,
                        item.mode.as_text()
                    ],
                )?;
            }
            SessionEvent::InputEdited { id: item, text } => {
                tx.waiting(id, *item)?;
                tx.execute(
                    "UPDATE inbox SET text = ?2 WHERE id = ?1",
                    params![item.as_bytes().as_slice(), text],
                )?;
            }
            SessionEvent::InputModeChanged { id: item, mode } => {
                tx.waiting(id, *item)?;
                tx.execute(
                    "UPDATE inbox SET mode = ?2 WHERE id = ?1",
                    params![item.as_bytes().as_slice(), mode.as_text()],
                )?;
            }
            SessionEvent::InputCancelled { id: item } => {
                tx.waiting(id, *item)?;
                tx.execute(
                    "DELETE FROM inbox WHERE id = ?1",
                    params![item.as_bytes().as_slice()],
                )?;
            }
            SessionEvent::InputDelivered { .. } => {
                return Err(StoreError::InvalidEvent(
                    "inbox items are delivered with deliver, not appended".into(),
                ));
            }
            SessionEvent::TurnStarted { .. } => tx.set_state(id, SessionState::Running)?,
            SessionEvent::TurnEnded { outcome } => {
                let state = match outcome {
                    TurnOutcome::Failed { .. } => SessionState::Error,
                    TurnOutcome::Done | TurnOutcome::Interrupted => SessionState::Idle,
                };
                tx.set_state(id, state)?;
            }
            SessionEvent::PermissionRequested { .. } => {
                tx.set_state(id, SessionState::WaitingForApproval)?;
            }
            SessionEvent::PermissionAnswered { .. } => tx.set_state(id, SessionState::Running)?,
            SessionEvent::ResponseStarted { .. }
            | SessionEvent::BlockCompleted { .. }
            | SessionEvent::ResponseCompleted { .. }
            | SessionEvent::ResponseAborted { .. }
            | SessionEvent::ToolResult { .. } => {}
        }

        tx.commit_event(id, seq, now, event)
    }

    /// Delivers an inbox item: removes it and appends `input.delivered`, in one transaction.
    fn deliver(&mut self, id: SessionId, item: InputId) -> Result<Written, StoreError> {
        let tx = self.transaction()?;
        let session = tx.session(id)?.ok_or(StoreError::NotFound(id))?;
        let waiting = tx.waiting(id, item)?;
        tx.execute(
            "DELETE FROM inbox WHERE id = ?1",
            params![item.as_bytes().as_slice()],
        )?;
        let event = SessionEvent::InputDelivered {
            id: item,
            text: waiting.text,
            mode: waiting.mode,
        };

        tx.commit_event(id, session.last_seq + 1, now_ms(), event)
    }

    fn add_grants(&mut self, grants: &[Grant]) -> Result<(), StoreError> {
        let tx = self.transaction()?;
        for grant in grants {
            tx.execute(
                "INSERT OR IGNORE INTO grants (scope, key, rule, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![grant.scope.as_text(), grant.key, grant.rule, now_ms()],
            )?;
        }
        tx.0.commit()?;

        Ok(())
    }
}

/// A write transaction on the writer's connection.
struct WriteTx<'c>(Transaction<'c>);

impl<'c> Deref for WriteTx<'c> {
    type Target = Transaction<'c>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl WriteTx<'_> {
    fn session(&self, id: SessionId) -> Result<Option<SessionInfo>, StoreError> {
        self.query_row(
            &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = ?1"),
            params![id.as_bytes().as_slice()],
            session_from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    /// The inbox item, if it's still waiting in this session.
    fn waiting(&self, session: SessionId, item: InputId) -> Result<InboxItem, StoreError> {
        self.query_row(
            "SELECT id, text, mode FROM inbox WHERE id = ?1 AND session = ?2",
            params![item.as_bytes().as_slice(), session.as_bytes().as_slice()],
            inbox_item_from_row,
        )
        .optional()?
        .ok_or(StoreError::InputNotWaiting(item))
    }

    fn set_state(&self, id: SessionId, state: SessionState) -> Result<(), StoreError> {
        self.execute(
            "UPDATE sessions SET state = ?2 WHERE id = ?1",
            params![id.as_bytes().as_slice(), state.as_text()],
        )?;

        Ok(())
    }

    /// Stores `event` as the session's `seq`, moves its `last_seq` there, and commits.
    fn commit_event(
        self,
        id: SessionId,
        seq: u64,
        now: i64,
        event: SessionEvent,
    ) -> Result<Written, StoreError> {
        let record = self.insert_event(id, seq, now, event)?;
        self.execute(
            "UPDATE sessions SET last_seq = ?2 WHERE id = ?1",
            params![id.as_bytes().as_slice(), seq_param(seq)],
        )?;
        let session = self.session(id)?.ok_or(StoreError::NotFound(id))?;
        self.0.commit()?;

        Ok(Written {
            session,
            record: Some(Arc::new(record)),
        })
    }

    fn insert_event(
        &self,
        session: SessionId,
        seq: u64,
        ts: i64,
        event: SessionEvent,
    ) -> Result<EventRecord, StoreError> {
        let (kind, version, payload) = event
            .encode()
            .ok_or_else(|| StoreError::InvalidEvent("event has no stored form".into()))?;
        let id = Uuid::now_v7();
        self.execute(
            "INSERT INTO events (session, seq, id, type, version, ts, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                session.as_bytes().as_slice(),
                seq_param(seq),
                id.as_bytes().as_slice(),
                kind,
                version,
                ts,
                payload.to_string()
            ],
        )?;

        Ok(EventRecord {
            session,
            seq,
            id,
            ts,
            event,
        })
    }
}
