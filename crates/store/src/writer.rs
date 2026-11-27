//! The single writer: one thread owns the only writing connection, so sequence numbers
//! are assigned in one place and are always gapless. Each write commits, then broadcasts
//! the new event to live subscribers, in `seq` order.

use std::sync::Arc;

use harness_proto::session::{
    EventRecord, InboxItem, InputId, SessionEvent, SessionId, SessionInfo, SessionState,
    TurnOutcome,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::read::{
    SESSION_COLUMNS, inbox_item_from_row, mode_str, seq_param, session_from_row, state_str,
};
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
        working_dir: Option<String>,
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
        grants: Vec<crate::read::Grant>,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Project(crate::projects::Command),
}

/// Runs until every `Store` handle (and so every sender) is dropped.
pub(crate) fn run(
    mut conn: Connection,
    mut commands: mpsc::Receiver<Command>,
    events: broadcast::Sender<Arc<EventRecord>>,
) {
    while let Some(command) = commands.blocking_recv() {
        let (result, reply) = match command {
            Command::Credential(command) => {
                crate::credentials::apply(&mut conn, command);
                continue;
            }
            Command::Project(command) => {
                crate::projects::apply(&mut conn, command);
                continue;
            }
            Command::Grant { grants, reply } => {
                let _ = reply.send(add_grants(&mut conn, &grants));
                continue;
            }
            Command::CreateSession {
                title,
                working_dir,
                reply,
            } => (create_session(&mut conn, title, working_dir), reply),
            Command::Append {
                session,
                event,
                reply,
            } => (append(&mut conn, session, event), reply),
            Command::Deliver { session, id, reply } => (deliver(&mut conn, session, id), reply),
        };
        if let Ok(Written {
            record: Some(record),
            ..
        }) = &result
        {
            // No receivers is fine: nobody is subscribed right now.
            let _ = events.send(Arc::clone(record));
        }
        let _ = reply.send(result);
    }
    tracing::debug!("store writer stopped");
}

fn create_session(
    conn: &mut Connection,
    title: Option<String>,
    working_dir: Option<String>,
) -> Result<Written, StoreError> {
    let id = Uuid::now_v7();
    let now = now_ms();
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO sessions (id, title, working_dir, created_at, archived_at, last_seq)
         VALUES (?1, ?2, ?3, ?4, NULL, 0)",
        params![id.as_bytes().as_slice(), title, working_dir, now],
    )?;
    let event = SessionEvent::Created { title, working_dir };
    let record = insert_event(&tx, id, 1, now, event)?;
    tx.execute(
        "UPDATE sessions SET last_seq = 1 WHERE id = ?1",
        params![id.as_bytes().as_slice()],
    )?;
    let session = load_session(&tx, id)?.ok_or(StoreError::NotFound(id))?;
    tx.commit()?;
    Ok(Written {
        session,
        record: Some(Arc::new(record)),
    })
}

fn append(
    conn: &mut Connection,
    id: SessionId,
    event: SessionEvent,
) -> Result<Written, StoreError> {
    let tx = conn.transaction()?;
    let session = load_session(&tx, id)?.ok_or(StoreError::NotFound(id))?;

    // Archiving an archived session (or unarchiving an active one) changes nothing, so it
    // appends nothing.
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
                "INSERT INTO inbox (id, session, position, text, mode) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    item.id.as_bytes().as_slice(),
                    id_bytes,
                    seq_param(seq),
                    item.text,
                    mode_str(item.mode)
                ],
            )?;
        }
        SessionEvent::InputEdited { id: item, text } => {
            waiting(&tx, id, *item)?;
            tx.execute(
                "UPDATE inbox SET text = ?2 WHERE id = ?1",
                params![item.as_bytes().as_slice(), text],
            )?;
        }
        SessionEvent::InputModeChanged { id: item, mode } => {
            waiting(&tx, id, *item)?;
            tx.execute(
                "UPDATE inbox SET mode = ?2 WHERE id = ?1",
                params![item.as_bytes().as_slice(), mode_str(*mode)],
            )?;
        }
        SessionEvent::InputCancelled { id: item } => {
            waiting(&tx, id, *item)?;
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
        SessionEvent::TurnStarted { .. } => set_state(&tx, id, SessionState::Running)?,
        SessionEvent::TurnEnded { outcome } => {
            let state = match outcome {
                TurnOutcome::Failed { .. } => SessionState::Error,
                TurnOutcome::Done | TurnOutcome::Interrupted => SessionState::Idle,
            };
            set_state(&tx, id, state)?;
        }
        SessionEvent::PermissionRequested { .. } => {
            set_state(&tx, id, SessionState::WaitingForApproval)?;
        }
        SessionEvent::PermissionAnswered { .. } => set_state(&tx, id, SessionState::Running)?,
        SessionEvent::ResponseStarted { .. }
        | SessionEvent::BlockCompleted { .. }
        | SessionEvent::ResponseCompleted { .. }
        | SessionEvent::ResponseAborted { .. }
        | SessionEvent::ToolResult { .. } => {}
    }
    let record = insert_event(&tx, id, seq, now, event)?;
    tx.execute(
        "UPDATE sessions SET last_seq = ?2 WHERE id = ?1",
        params![id_bytes, seq_param(seq)],
    )?;
    let session = load_session(&tx, id)?.ok_or(StoreError::NotFound(id))?;
    tx.commit()?;
    Ok(Written {
        session,
        record: Some(Arc::new(record)),
    })
}

/// Delivers an inbox item: removes it and appends `input.delivered`, in one transaction.
fn deliver(conn: &mut Connection, id: SessionId, item: InputId) -> Result<Written, StoreError> {
    let tx = conn.transaction()?;
    let session = load_session(&tx, id)?.ok_or(StoreError::NotFound(id))?;
    let waiting = waiting(&tx, id, item)?;
    tx.execute(
        "DELETE FROM inbox WHERE id = ?1",
        params![item.as_bytes().as_slice()],
    )?;
    let seq = session.last_seq + 1;
    let event = SessionEvent::InputDelivered {
        id: item,
        text: waiting.text,
        mode: waiting.mode,
    };
    let record = insert_event(&tx, id, seq, now_ms(), event)?;
    tx.execute(
        "UPDATE sessions SET last_seq = ?2 WHERE id = ?1",
        params![id.as_bytes().as_slice(), seq_param(seq)],
    )?;
    let session = load_session(&tx, id)?.ok_or(StoreError::NotFound(id))?;
    tx.commit()?;
    Ok(Written {
        session,
        record: Some(Arc::new(record)),
    })
}

/// The inbox item, if it's still waiting in this session.
fn waiting(
    tx: &Transaction<'_>,
    session: SessionId,
    item: InputId,
) -> Result<InboxItem, StoreError> {
    tx.query_row(
        "SELECT id, text, mode FROM inbox WHERE id = ?1 AND session = ?2",
        params![item.as_bytes().as_slice(), session.as_bytes().as_slice()],
        inbox_item_from_row,
    )
    .optional()?
    .ok_or(StoreError::InputNotWaiting(item))
}

fn add_grants(conn: &mut Connection, grants: &[crate::read::Grant]) -> Result<(), StoreError> {
    let tx = conn.transaction()?;
    for grant in grants {
        tx.execute(
            "INSERT OR IGNORE INTO grants (scope, key, rule, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                crate::read::scope_str(grant.scope),
                grant.key,
                grant.rule,
                now_ms()
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn set_state(tx: &Transaction<'_>, id: SessionId, state: SessionState) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE sessions SET state = ?2 WHERE id = ?1",
        params![id.as_bytes().as_slice(), state_str(state)],
    )?;
    Ok(())
}

fn insert_event(
    tx: &Transaction<'_>,
    session: SessionId,
    seq: u64,
    ts: i64,
    event: SessionEvent,
) -> Result<EventRecord, StoreError> {
    let (kind, version, payload) = event
        .encode()
        .ok_or_else(|| StoreError::InvalidEvent("event has no stored form".into()))?;
    let id = Uuid::now_v7();
    tx.execute(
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

fn load_session(tx: &Transaction<'_>, id: SessionId) -> Result<Option<SessionInfo>, StoreError> {
    tx.query_row(
        &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = ?1"),
        params![id.as_bytes().as_slice()],
        session_from_row,
    )
    .optional()
    .map_err(Into::into)
}
