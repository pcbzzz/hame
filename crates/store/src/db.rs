//! Connections: the single writing connection (which also runs migrations and broadcasts
//! committed events) and a small pool of read-only ones.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hame_proto::control::session::EventRecord;
use rusqlite::{Connection, OpenFlags};
use tokio::sync::broadcast;

use crate::StoreError;

/// Migrations in order; `MIGRATIONS[n]` takes the schema from version `n` to `n + 1`.
/// Never edit a migration that has shipped; add a new one.
const MIGRATIONS: &[&str] = &[
    // 1: sessions and their events.
    r"
    CREATE TABLE sessions (
        id          BLOB PRIMARY KEY,
        title       TEXT,
        working_dir TEXT,
        created_at  INTEGER NOT NULL,
        archived_at INTEGER,
        last_seq    INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE events (
        pos     INTEGER PRIMARY KEY,
        session BLOB    NOT NULL REFERENCES sessions(id),
        seq     INTEGER NOT NULL,
        id      BLOB    NOT NULL UNIQUE,
        type    TEXT    NOT NULL,
        version INTEGER NOT NULL,
        ts      INTEGER NOT NULL,
        payload TEXT    NOT NULL,
        UNIQUE (session, seq)
    ) STRICT;
    ",
    // 2: provider credentials (metadata only; secrets live in the keychain or a private
    // file), and every id ever issued, so ids are never reused.
    r"
    CREATE TABLE credentials (
        id         TEXT PRIMARY KEY,
        provider   TEXT    NOT NULL,
        label      TEXT,
        hint       TEXT    NOT NULL,
        created_at INTEGER NOT NULL,
        is_default INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE credential_ids (
        id TEXT PRIMARY KEY
    ) STRICT;
    ",
    // 3: trusted projects, by canonical path. Adding a project is trusting it.
    r"
    CREATE TABLE projects (
        path     TEXT PRIMARY KEY,
        added_at INTEGER NOT NULL
    ) STRICT;
    ",
    // 4: the agent loop: each session's state (idle, running, error), and the messages
    // waiting in its inbox, in the order they were added.
    r"
    ALTER TABLE sessions ADD COLUMN state TEXT NOT NULL DEFAULT 'idle';

    CREATE TABLE inbox (
        id       BLOB PRIMARY KEY,
        session  BLOB    NOT NULL REFERENCES sessions(id),
        position INTEGER NOT NULL,
        text     TEXT    NOT NULL,
        mode     TEXT    NOT NULL
    ) STRICT;

    CREATE INDEX inbox_by_session ON inbox (session, position);
    ",
    // 5: "don't ask again" grants from permission prompts: allow rules for a session,
    // project or workspace (the key is the session id or the folder).
    r"
    CREATE TABLE grants (
        id         INTEGER PRIMARY KEY,
        scope      TEXT    NOT NULL,
        key        TEXT    NOT NULL,
        rule       TEXT    NOT NULL,
        created_at INTEGER NOT NULL,
        UNIQUE (scope, key, rule)
    ) STRICT;
    ",
    // 6: every session has a working folder. SQLite can't add NOT NULL to a column, so the
    // table is rebuilt.
    r"
    CREATE TABLE sessions_new (
        id          BLOB PRIMARY KEY,
        title       TEXT,
        working_dir TEXT    NOT NULL,
        created_at  INTEGER NOT NULL,
        archived_at INTEGER,
        last_seq    INTEGER NOT NULL,
        state       TEXT    NOT NULL DEFAULT 'idle'
    ) STRICT;

    INSERT INTO sessions_new (id, title, working_dir, created_at, archived_at, last_seq, state)
        SELECT id, title, working_dir, created_at, archived_at, last_seq, state FROM sessions;

    DROP TABLE sessions;
    ALTER TABLE sessions_new RENAME TO sessions;
    ",
];

/// The schema version this build writes.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_IDLE_READERS: usize = 4;

/// The only writing connection, and where committed events are broadcast.
#[derive(Debug)]
pub(crate) struct Writer {
    conn: Mutex<Connection>,
    events: broadcast::Sender<Arc<EventRecord>>,
}

impl Writer {
    /// Opens (creating if needed) the database at `path` and brings its schema up to date.
    pub(crate) fn open(path: &Path, broadcast_capacity: usize) -> Result<Self, StoreError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|source| StoreError::CreateDir {
                path: dir.to_path_buf(),
                source,
            })?;
        }
        let mut conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Self::migrate(&mut conn)?;

        Ok(Self {
            conn: Mutex::new(conn),
            events: broadcast::channel(broadcast_capacity).0,
        })
    }

    /// Runs `f` in a transaction and commits it, then broadcasts the events it wrote. The
    /// lock is held until they're sent, so they go out in `seq` order.
    pub(crate) fn transaction<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<(T, Vec<Arc<EventRecord>>), StoreError>,
    ) -> Result<T, StoreError> {
        // A panicking closure poisons the lock, but its transaction rolled back as it
        // unwound, so the connection is still sound.
        let mut conn = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        let tx = conn.transaction()?;
        let (value, written) = f(&tx)?;
        tx.commit()?;
        for record in written {
            // No receivers is fine: nobody is subscribed right now.
            let _ = self.events.send(record);
        }

        Ok(value)
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Arc<EventRecord>> {
        self.events.subscribe()
    }

    /// Brings the database up to [`SCHEMA_VERSION`]. Safe to run on every start.
    ///
    /// Foreign keys are off while migrations run, since rebuilding a table that others
    /// refer to (SQLite's way to change a column) would otherwise break them midway;
    /// afterwards every reference is checked.
    fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
        let current: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if current > SCHEMA_VERSION {
            return Err(StoreError::NewerSchema {
                found: current,
                supported: SCHEMA_VERSION,
            });
        }

        conn.pragma_update(None, "foreign_keys", "OFF")?;
        for (index, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
            let target = index as u32 + 1;
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", target)?;
            tx.commit()?;
            tracing::info!(version = target, "applied database migration");
        }

        let broken: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
            [],
            |row| row.get(0),
        )?;
        if broken {
            return Err(StoreError::Corrupt(
                "a migration broke a reference between tables".into(),
            ));
        }
        conn.pragma_update(None, "foreign_keys", "ON")?;

        Ok(())
    }
}

/// Read-only connections, opened on demand and kept idle for reuse. WAL mode lets them read
/// while the writer writes.
#[derive(Debug)]
pub(crate) struct Readers {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
}

impl Readers {
    pub(crate) fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            idle: Mutex::new(Vec::new()),
        }
    }

    /// Runs `f` with a read-only connection.
    pub(crate) fn with<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let idle = self
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let conn = match idle {
            Some(conn) => conn,
            None => self.open()?,
        };

        let result = f(&conn);

        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if idle.len() < MAX_IDLE_READERS {
            idle.push(conn);
        }

        result
    }

    fn open(&self) -> Result<Connection, StoreError> {
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.pragma_update(None, "query_only", "ON")?;
        conn.busy_timeout(BUSY_TIMEOUT)?;

        Ok(conn)
    }
}
