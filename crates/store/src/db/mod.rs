//! Connections: the single writing connection (which also runs migrations and broadcasts
//! committed events) and a small pool of read-only ones.

pub(crate) mod named;
mod schema;

pub use schema::SCHEMA_VERSION;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hame_proto::control::session::EventRecord;
use rusqlite::{Connection, OpenFlags};
use tokio::sync::broadcast;

use crate::StoreError;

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
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        schema::migrate(&mut conn)?;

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
