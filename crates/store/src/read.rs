//! Read-only connections, kept in a small pool and used from blocking tasks so reads never
//! wait on the writer (WAL mode lets them run concurrently).

use std::path::PathBuf;
use std::sync::Mutex;

use harness_proto::control::session::{
    EventRecord, GrantScope, InboxItem, InputMode, Seq, SessionEvent, SessionId, SessionInfo,
    SessionState,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use uuid::Uuid;

use crate::{StoreError, schema};

const MAX_IDLE: usize = 4;

#[derive(Debug)]
pub(crate) struct Readers {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
}

impl Readers {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            idle: Mutex::new(Vec::new()),
        }
    }

    /// Runs `f` with a read-only connection.
    pub(crate) fn with<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let conn = match self.idle.lock().expect("reader pool poisoned").pop() {
            Some(conn) => conn,
            None => {
                let conn = Connection::open_with_flags(
                    &self.path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )?;
                schema::configure_reader(&conn)?;
                conn
            }
        };
        let result = f(&conn);
        let mut idle = self.idle.lock().expect("reader pool poisoned");
        if idle.len() < MAX_IDLE {
            idle.push(conn);
        }

        result
    }
}

/// The `sessions` columns [`session_from_row`] reads, in order.
pub(crate) const SESSION_COLUMNS: &str =
    "id, title, working_dir, created_at, archived_at, last_seq, state";

pub(crate) fn session_from_row(row: &Row<'_>) -> rusqlite::Result<SessionInfo> {
    let id: Vec<u8> = row.get(0)?;
    let archived_at: Option<i64> = row.get(4)?;
    let state: String = row.get(6)?;
    Ok(SessionInfo {
        id: uuid_from(&id, 0)?,
        title: row.get(1)?,
        working_dir: row.get(2)?,
        created_at: row.get(3)?,
        archived: archived_at.is_some(),
        last_seq: get_seq(row, 5)?,
        state: state_from_str(&state).ok_or_else(|| text_error(6, "session state", &state))?,
    })
}

pub(crate) fn state_str(state: SessionState) -> &'static str {
    match state {
        SessionState::Idle => "idle",
        SessionState::Running => "running",
        SessionState::WaitingForApproval => "waiting_for_approval",
        SessionState::Error => "error",
    }
}

fn state_from_str(s: &str) -> Option<SessionState> {
    Some(match s {
        "idle" => SessionState::Idle,
        "running" => SessionState::Running,
        "waiting_for_approval" => SessionState::WaitingForApproval,
        "error" => SessionState::Error,
        _ => return None,
    })
}

pub(crate) fn mode_str(mode: InputMode) -> &'static str {
    match mode {
        InputMode::Queue => "queue",
        InputMode::Steer => "steer",
    }
}

fn mode_from_str(s: &str) -> Option<InputMode> {
    Some(match s {
        "queue" => InputMode::Queue,
        "steer" => InputMode::Steer,
        _ => return None,
    })
}

fn text_error(column: usize, what: &str, value: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        column,
        rusqlite::types::Type::Text,
        format!("unknown {what} `{value}`").into(),
    )
}

pub(crate) fn inbox_item_from_row(row: &Row<'_>) -> rusqlite::Result<InboxItem> {
    let id: Vec<u8> = row.get(0)?;
    let mode: String = row.get(2)?;
    Ok(InboxItem {
        id: uuid_from(&id, 0)?,
        text: row.get(1)?,
        mode: mode_from_str(&mode).ok_or_else(|| text_error(2, "input mode", &mode))?,
    })
}

/// Grants that apply: those for this session, and for any of `folders` (the project and
/// workspace), as `(scope, key, rule)`.
pub(crate) fn grants(
    conn: &Connection,
    session: SessionId,
    folders: &[String],
) -> Result<Vec<Grant>, StoreError> {
    let mut stmt = conn.prepare_cached("SELECT scope, key, rule FROM grants ORDER BY id")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let session = session.to_string();
    let mut out = Vec::new();
    for row in rows {
        let (scope, key, rule) = row?;
        let applies = match scope.as_str() {
            "session" => key == session,
            "project" | "workspace" => folders.contains(&key),
            _ => false,
        };
        if applies {
            out.push(Grant {
                scope: match scope.as_str() {
                    "session" => GrantScope::Session,
                    "project" => GrantScope::Project,
                    _ => GrantScope::Workspace,
                },
                key,
                rule,
            });
        }
    }

    Ok(out)
}

/// A stored "don't ask again" grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub scope: GrantScope,
    /// The session id, or the project or workspace folder.
    pub key: String,
    pub rule: String,
}

pub(crate) fn scope_str(scope: GrantScope) -> &'static str {
    match scope {
        GrantScope::Session => "session",
        GrantScope::Project => "project",
        GrantScope::Workspace => "workspace",
    }
}

/// The messages waiting in a session's inbox, oldest first.
pub(crate) fn inbox(conn: &Connection, session: SessionId) -> Result<Vec<InboxItem>, StoreError> {
    let mut stmt = conn
        .prepare_cached("SELECT id, text, mode FROM inbox WHERE session = ?1 ORDER BY position")?;
    let rows = stmt.query_map(params![session.as_bytes().as_slice()], inbox_item_from_row)?;
    rows.collect::<Result<_, _>>().map_err(Into::into)
}

/// Reads a sequence number. SQLite integers are signed; a negative one means corruption.
pub(crate) fn get_seq(row: &Row<'_>, column: usize) -> rusqlite::Result<Seq> {
    let value: i64 = row.get(column)?;
    Seq::try_from(value).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Integer,
            Box::new(e),
        )
    })
}

/// Converts a sequence number for SQLite.
pub(crate) fn seq_param(seq: Seq) -> i64 {
    i64::try_from(seq).expect("sequence numbers stay far below i64::MAX")
}

fn uuid_from(bytes: &[u8], column: usize) -> rusqlite::Result<Uuid> {
    Uuid::from_slice(bytes).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Blob, Box::new(e))
    })
}

pub(crate) fn session(conn: &Connection, id: SessionId) -> Result<Option<SessionInfo>, StoreError> {
    conn.query_row(
        &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = ?1"),
        params![id.as_bytes().as_slice()],
        session_from_row,
    )
    .optional()
    .map_err(Into::into)
}

pub(crate) fn list_sessions(
    conn: &Connection,
    include_archived: bool,
) -> Result<Vec<SessionInfo>, StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {SESSION_COLUMNS} FROM sessions
         WHERE ?1 OR archived_at IS NULL
         ORDER BY created_at DESC, id DESC"
    ))?;
    let rows = stmt.query_map(params![include_archived], session_from_row)?;
    rows.collect::<Result<_, _>>().map_err(Into::into)
}

/// Events of `session` with `seq > after`, oldest first, at most `limit`.
pub(crate) fn events_after(
    conn: &Connection,
    session: SessionId,
    after: Seq,
    limit: usize,
) -> Result<Vec<EventRecord>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT seq, id, type, version, ts, payload FROM events
         WHERE session = ?1 AND seq > ?2
         ORDER BY seq
         LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![
        session.as_bytes().as_slice(),
        seq_param(after),
        limit as i64
    ])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let id: Vec<u8> = row.get(1)?;
        let kind: String = row.get(2)?;
        let version: u32 = row.get(3)?;
        let payload: String = row.get(5)?;
        let payload =
            serde_json::from_str(&payload).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        let event = SessionEvent::decode(&kind, version, payload)?;
        records.push(EventRecord {
            session,
            seq: get_seq(row, 0)?,
            id: uuid_from(&id, 1)?,
            ts: row.get(4)?,
            event,
        });
    }

    Ok(records)
}
