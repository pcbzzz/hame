//! Sessions: each one's event log, the tables derived from it in the same transaction as
//! every event (`sessions` here, the inbox in [`inbox`]), and live subscriptions to it.

mod inbox;
pub(crate) mod subscription;

use std::sync::Arc;

use hame_proto::control::session::{
    EventRecord, Seq, SessionEvent, SessionId, SessionInfo, SessionState, TurnOutcome,
};
use rusqlite::{Row, params};
use uuid::Uuid;

use crate::StoreError;
use crate::db::sql::{FromRow, Named};
use crate::store::{Read, Write};

/// The session after a write, and the event that was appended (if any).
#[derive(Debug, Clone)]
pub struct Written {
    pub session: SessionInfo,
    pub record: Option<Arc<EventRecord>>,
}

impl FromRow for SessionInfo {
    const TABLE: &str = "sessions";
    const COLUMNS: &str = "id, title, working_dir, created_at, archived_at, last_seq, state";

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(SessionInfo {
            id: row.get("id")?,
            title: row.get("title")?,
            working_dir: row.get("working_dir")?,
            created_at: row.get("created_at")?,
            archived: row.get::<_, Option<i64>>("archived_at")?.is_some(),
            last_seq: row.get("last_seq")?,
            state: row.get::<_, Named<SessionState>>("state")?.0,
        })
    }
}

impl Read<'_> {
    pub fn session(&self, id: SessionId) -> Result<Option<SessionInfo>, StoreError> {
        self.one("WHERE id = ?1", [id])
    }

    /// Sessions, newest first.
    pub fn sessions(&self, include_archived: bool) -> Result<Vec<SessionInfo>, StoreError> {
        self.all(
            "WHERE ?1 OR archived_at IS NULL ORDER BY created_at DESC, id DESC",
            [include_archived],
        )
    }

    /// Stored events of `session` with `seq > after`, oldest first, at most `limit`.
    pub fn events_after(
        &self,
        session: SessionId,
        after: Seq,
        limit: usize,
    ) -> Result<Vec<EventRecord>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT seq, id, type, version, ts, payload FROM events
             WHERE session = ?1 AND seq > ?2
             ORDER BY seq
             LIMIT ?3",
        )?;
        let mut rows = stmt.query(params![session, after, limit])?;

        let mut records = Vec::new();
        while let Some(row) = rows.next()? {
            let kind: String = row.get("type")?;
            let payload: String = row.get("payload")?;
            let payload =
                serde_json::from_str(&payload).map_err(|e| StoreError::Corrupt(e.to_string()))?;
            records.push(EventRecord {
                session,
                seq: row.get("seq")?,
                id: row.get("id")?,
                ts: row.get("ts")?,
                event: SessionEvent::decode(&kind, row.get("version")?, payload)?,
            });
        }

        Ok(records)
    }
}

impl Write<'_> {
    /// Creates a session; its first event (`seq` 1) is `session.created`.
    pub fn create_session(
        &mut self,
        title: Option<String>,
        working_dir: String,
    ) -> Result<Written, StoreError> {
        let id = Uuid::now_v7();
        self.conn.execute(
            "INSERT INTO sessions (id, title, working_dir, created_at, archived_at, last_seq)
             VALUES (?1, ?2, ?3, ?4, NULL, 0)",
            params![id, title, working_dir, self.now],
        )?;

        self.record(id, 1, SessionEvent::Created { title, working_dir })
    }

    /// Appends an event to a session and applies it to the derived tables. Returns the
    /// session as it is afterwards; the record is `None` when the event would change
    /// nothing (archiving an archived session, or unarchiving an active one).
    pub fn append(&mut self, id: SessionId, event: SessionEvent) -> Result<Written, StoreError> {
        let session = self.session(id)?.ok_or(StoreError::NotFound(id))?;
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

        let seq = session.last_seq + 1;
        match &event {
            SessionEvent::Created { .. } => {
                return Err(StoreError::InvalidEvent(
                    "sessions are created with create_session, not appended".into(),
                ));
            }
            SessionEvent::InputDelivered { .. } => {
                return Err(StoreError::InvalidEvent(
                    "inbox items are delivered with deliver, not appended".into(),
                ));
            }
            SessionEvent::Unknown => {
                return Err(StoreError::InvalidEvent(
                    "cannot store an unknown event".into(),
                ));
            }
            SessionEvent::Renamed { title } => {
                self.conn.execute(
                    "UPDATE sessions SET title = ?2 WHERE id = ?1",
                    params![id, title],
                )?;
            }
            SessionEvent::Archived => {
                self.conn.execute(
                    "UPDATE sessions SET archived_at = ?2 WHERE id = ?1",
                    params![id, self.now],
                )?;
            }
            SessionEvent::Unarchived => {
                self.conn
                    .execute("UPDATE sessions SET archived_at = NULL WHERE id = ?1", [id])?;
            }
            SessionEvent::InputAdded { item } => self.add_input(id, seq, item)?,
            SessionEvent::InputEdited { id: item, text } => self.edit_input(id, *item, text)?,
            SessionEvent::InputModeChanged { id: item, mode } => {
                self.set_input_mode(id, *item, *mode)?;
            }
            SessionEvent::InputCancelled { id: item } => self.cancel_input(id, *item)?,
            SessionEvent::TurnStarted { .. } | SessionEvent::PermissionAnswered { .. } => {
                self.set_state(id, SessionState::Running)?;
            }
            SessionEvent::TurnEnded { outcome } => {
                let state = match outcome {
                    TurnOutcome::Failed { .. } => SessionState::Error,
                    TurnOutcome::Done | TurnOutcome::Interrupted => SessionState::Idle,
                };
                self.set_state(id, state)?;
            }
            SessionEvent::PermissionRequested { .. } => {
                self.set_state(id, SessionState::WaitingForApproval)?;
            }
            SessionEvent::ResponseStarted { .. }
            | SessionEvent::BlockCompleted { .. }
            | SessionEvent::ResponseCompleted { .. }
            | SessionEvent::ResponseAborted { .. }
            | SessionEvent::ToolResult { .. } => {}
        }

        self.record(id, seq, event)
    }

    fn set_state(&self, id: SessionId, state: SessionState) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE sessions SET state = ?2 WHERE id = ?1",
            params![id, Named(state)],
        )?;

        Ok(())
    }

    /// Stores `event` as the session's `seq`, moves its `last_seq` there, and queues the
    /// record for broadcast.
    pub(crate) fn record(
        &mut self,
        id: SessionId,
        seq: Seq,
        event: SessionEvent,
    ) -> Result<Written, StoreError> {
        let (kind, version, payload) = event
            .encode()
            .ok_or_else(|| StoreError::InvalidEvent("event has no stored form".into()))?;
        let record = Arc::new(EventRecord {
            session: id,
            seq,
            id: Uuid::now_v7(),
            ts: self.now,
            event,
        });

        self.conn.execute(
            "INSERT INTO events (session, seq, id, type, version, ts, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                seq,
                record.id,
                kind,
                version,
                self.now,
                payload.to_string()
            ],
        )?;
        self.conn.execute(
            "UPDATE sessions SET last_seq = ?2 WHERE id = ?1",
            params![id, seq],
        )?;
        let session = self.session(id)?.ok_or(StoreError::NotFound(id))?;
        self.written.push(Arc::clone(&record));

        Ok(Written {
            session,
            record: Some(record),
        })
    }
}
