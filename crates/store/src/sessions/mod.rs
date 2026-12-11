//! Sessions: each one's event log, the tables derived from it in the same transaction as
//! every event (`sessions` here, the inbox in [`inbox`]), and live subscriptions to it.

pub(crate) mod inbox;
pub(crate) mod subscription;
pub(crate) mod tasks;

use std::collections::HashSet;
use std::sync::Arc;

use hame_proto::control::config::PermissionMode;
use hame_proto::control::session::{
    EventRecord, Seq, SessionEvent, SessionId, SessionInfo, SessionState, TurnOutcome,
};
use rusqlite::{OptionalExtension, Row, params};
use uuid::Uuid;

use crate::StoreError;
use crate::db::sql::{FromRow, Named};
use crate::store::Tx;

/// The session after a write, and the event that was appended (if any).
#[derive(Debug, Clone)]
pub struct Written {
    pub session: SessionInfo,
    pub record: Option<Arc<EventRecord>>,
}

/// The `sessions` columns [`SessionInfo::from_row`] reads.
const COLUMNS: &str = "id, title, working_dir, current_dir, created_at, archived_at, last_seq, \
     state, model, reasoning, mode";

/// Sessions and their event logs.
#[derive(Debug)]
pub struct Sessions<'t>(pub(crate) &'t Tx<'t>);

impl Sessions<'_> {
    pub fn get(&self, id: SessionId) -> Result<Option<SessionInfo>, StoreError> {
        self.0
            .conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM sessions WHERE id = ?1"))?
            .query_row([id], SessionInfo::from_row)
            .optional()
            .map_err(Into::into)
    }

    /// Sessions, newest first.
    pub fn list(&self, include_archived: bool) -> Result<Vec<SessionInfo>, StoreError> {
        let mut stmt = self.0.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM sessions
             WHERE ?1 OR archived_at IS NULL
             ORDER BY created_at DESC, id DESC"
        ))?;
        let rows = stmt.query_map([include_archived], SessionInfo::from_row)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Every stored event of `session`, oldest first: what a model request is built from.
    pub fn log(&self, session: SessionId) -> Result<Vec<EventRecord>, StoreError> {
        self.events(
            session,
            "SELECT seq, id, type, version, ts, payload FROM events
             WHERE session = ?1
             ORDER BY seq",
            params![session],
            usize::MAX,
        )
    }

    /// Stored events of `session` with `after < seq < before` (no upper bound without
    /// `before`), newest first, as many as fit in `budget` bytes of payload and always at
    /// least one.
    pub fn page(
        &self,
        session: SessionId,
        after: Seq,
        before: Option<Seq>,
        budget: usize,
    ) -> Result<Vec<EventRecord>, StoreError> {
        self.events(
            session,
            "SELECT seq, id, type, version, ts, payload FROM events
             WHERE session = ?1 AND seq > ?2 AND (?3 IS NULL OR seq < ?3)
             ORDER BY seq DESC",
            params![session, after, before],
            budget,
        )
    }

    /// Runs a query for `session`'s events, in the query's order, stopping before the event
    /// that would take the payloads read past `budget` bytes.
    fn events(
        &self,
        session: SessionId,
        sql: &str,
        params: impl rusqlite::Params,
        budget: usize,
    ) -> Result<Vec<EventRecord>, StoreError> {
        let mut stmt = self.0.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;

        let mut records = Vec::new();
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let payload: String = row.get("payload")?;
            bytes += payload.len();
            if !records.is_empty() && bytes > budget {
                break;
            }
            let kind: String = row.get("type")?;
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

    /// Every attachment an event refers to, by hash.
    pub fn attachments(&self) -> Result<HashSet<String>, StoreError> {
        let mut stmt = self.0.conn.prepare_cached("SELECT hash FROM attachments")?;
        let rows = stmt.query_map([], |row| row.get(0))?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Creates a session; its first event (`seq` 1) is `session.created`.
    pub fn create(
        &self,
        title: Option<String>,
        working_dir: String,
    ) -> Result<Written, StoreError> {
        let session = self.0.conn.query_row(
            &format!(
                "INSERT INTO sessions
                 (id, title, working_dir, current_dir, created_at, archived_at, last_seq)
                 VALUES (?1, ?2, ?3, ?3, ?4, NULL, 0)
                 RETURNING {COLUMNS}"
            ),
            params![Uuid::now_v7(), title, working_dir, self.0.now],
            SessionInfo::from_row,
        )?;

        self.commit(session, SessionEvent::Created { title, working_dir })
    }

    /// Appends an event to a session. Returns the session as it is afterwards; the record
    /// is `None` when the event would change nothing (archiving an archived session, or
    /// unarchiving an active one).
    pub fn append(&self, id: SessionId, event: SessionEvent) -> Result<Written, StoreError> {
        let refused = match &event {
            SessionEvent::Created { .. } => Some("sessions are created with create, not appended"),
            SessionEvent::InputDelivered { .. } => {
                Some("inbox items are delivered with deliver, not appended")
            }
            SessionEvent::Unknown => Some("cannot store an unknown event"),
            _ => None,
        };
        if let Some(reason) = refused {
            return Err(StoreError::InvalidEvent(reason.into()));
        }

        let session = self.existing(id)?;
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

        self.commit(session, event)
    }

    /// Applies `event` to every derived table, then stores it as the session's next `seq`
    /// and queues it for broadcast. Every event is written through here.
    pub(crate) fn commit(
        &self,
        session: SessionInfo,
        event: SessionEvent,
    ) -> Result<Written, StoreError> {
        let (id, seq) = (session.id, session.last_seq + 1);
        self.project(id, &event)?;
        self.0.inbox().project(id, seq, &event)?;
        self.0.tasks().project(id, &event)?;
        for attachment in event.attachments() {
            self.0.conn.execute(
                "INSERT OR IGNORE INTO attachments (hash) VALUES (?1)",
                [&attachment.hash],
            )?;
        }

        let (kind, version, payload) = event
            .encode()
            .ok_or_else(|| StoreError::InvalidEvent("event has no stored form".into()))?;
        let record = Arc::new(EventRecord {
            session: id,
            seq,
            id: Uuid::now_v7(),
            ts: self.0.now,
            event,
        });
        self.0.conn.execute(
            "INSERT INTO events (session, seq, id, type, version, ts, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                seq,
                record.id,
                kind,
                version,
                record.ts,
                payload.to_string()
            ],
        )?;
        let session = self.0.conn.query_row(
            &format!("UPDATE sessions SET last_seq = ?2 WHERE id = ?1 RETURNING {COLUMNS}"),
            params![id, seq],
            SessionInfo::from_row,
        )?;
        self.0.broadcast(Arc::clone(&record));

        Ok(Written {
            session,
            record: Some(record),
        })
    }

    /// How an event changes the `sessions` table; events it doesn't mention leave it alone.
    fn project(&self, id: SessionId, event: &SessionEvent) -> Result<(), StoreError> {
        let conn = self.0.conn;
        match event {
            SessionEvent::Renamed { title } => {
                conn.execute(
                    "UPDATE sessions SET title = ?2 WHERE id = ?1",
                    params![id, title],
                )?;
            }
            SessionEvent::Archived => {
                conn.execute(
                    "UPDATE sessions SET archived_at = ?2 WHERE id = ?1",
                    params![id, self.0.now],
                )?;
            }
            SessionEvent::Unarchived => {
                conn.execute("UPDATE sessions SET archived_at = NULL WHERE id = ?1", [id])?;
            }
            SessionEvent::CurrentDirChanged { dir } => {
                conn.execute(
                    "UPDATE sessions SET current_dir = ?2 WHERE id = ?1",
                    params![id, dir],
                )?;
            }
            SessionEvent::SettingsChanged {
                model,
                reasoning,
                mode,
            } => {
                conn.execute(
                    "UPDATE sessions SET model = ?2, reasoning = ?3, mode = ?4 WHERE id = ?1",
                    params![id, model, reasoning, mode.map(Named)],
                )?;
            }
            SessionEvent::TurnStarted { .. }
            | SessionEvent::PermissionAnswered { .. }
            | SessionEvent::QuestionAnswered { .. } => {
                self.set_state(id, SessionState::Running)?;
            }
            SessionEvent::PermissionRequested { .. } => {
                self.set_state(id, SessionState::WaitingForApproval)?;
            }
            SessionEvent::QuestionAsked { .. } => {
                self.set_state(id, SessionState::WaitingForAnswer)?;
            }
            SessionEvent::TurnEnded { outcome } => {
                let state = match outcome {
                    TurnOutcome::Failed { .. } => SessionState::Error,
                    TurnOutcome::Done | TurnOutcome::Interrupted => SessionState::Idle,
                };
                self.set_state(id, state)?;
            }
            SessionEvent::Created { .. }
            | SessionEvent::PermissionReviewed { .. }
            | SessionEvent::InputAdded { .. }
            | SessionEvent::InputEdited { .. }
            | SessionEvent::InputModeChanged { .. }
            | SessionEvent::InputCancelled { .. }
            | SessionEvent::InputDelivered { .. }
            | SessionEvent::ResponseStarted { .. }
            | SessionEvent::BlockCompleted { .. }
            | SessionEvent::ResponseCompleted { .. }
            | SessionEvent::ResponseAborted { .. }
            | SessionEvent::ToolResult { .. }
            | SessionEvent::TaskChanged { .. }
            | SessionEvent::TaskDeleted { .. }
            | SessionEvent::ContextUpdated { .. }
            | SessionEvent::Compacted { .. }
            | SessionEvent::ShellStarted { .. }
            | SessionEvent::ShellEnded { .. }
            | SessionEvent::Unknown => {}
        }

        Ok(())
    }

    fn set_state(&self, id: SessionId, state: SessionState) -> Result<(), StoreError> {
        self.0.conn.execute(
            "UPDATE sessions SET state = ?2 WHERE id = ?1",
            params![id, Named(state)],
        )?;

        Ok(())
    }

    fn existing(&self, id: SessionId) -> Result<SessionInfo, StoreError> {
        self.get(id)?.ok_or(StoreError::NotFound(id))
    }
}

impl FromRow for SessionInfo {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(SessionInfo {
            id: row.get("id")?,
            title: row.get("title")?,
            working_dir: row.get("working_dir")?,
            current_dir: row.get("current_dir")?,
            created_at: row.get("created_at")?,
            archived: row.get::<_, Option<i64>>("archived_at")?.is_some(),
            last_seq: row.get("last_seq")?,
            state: row.get::<_, Named<SessionState>>("state")?.0,
            model: row.get("model")?,
            reasoning: row.get("reasoning")?,
            mode: row
                .get::<_, Option<Named<PermissionMode>>>("mode")?
                .map(|m| m.0),
        })
    }
}
