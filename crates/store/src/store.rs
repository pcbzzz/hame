//! The store handle, and the transaction every domain handle works in.

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hame_proto::control::session::{EventRecord, Seq, SessionId};
use rusqlite::Connection;

use crate::StoreError;
use crate::db::{Readers, Writer};
use crate::grants::Grants;
use crate::models::Models;
use crate::projects::Projects;
use crate::providers::Providers;
use crate::sessions::Sessions;
use crate::sessions::inbox::Inbox;
use crate::sessions::subscription::Subscription;

/// Tuning knobs, mainly so tests can force edge cases.
#[derive(Debug, Clone, Copy)]
pub struct StoreOptions {
    /// How many live events a slow subscriber can fall behind before it refills from the
    /// database.
    pub broadcast_capacity: usize,
    /// How many stored events a subscription reads per query.
    pub page_size: usize,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            broadcast_capacity: 1024,
            page_size: 500,
        }
    }
}

/// The daemon's database. Shared as `Arc<Store>`: reads and writes run on blocking threads,
/// and subscriptions page from it.
#[derive(Debug)]
pub struct Store {
    writer: Writer,
    readers: Readers,
    options: StoreOptions,
}

impl Store {
    /// Opens (creating if needed) the database at `path` and applies migrations.
    pub fn open(path: &Path) -> Result<Arc<Self>, StoreError> {
        Self::open_with(path, StoreOptions::default())
    }

    pub fn open_with(path: &Path, options: StoreOptions) -> Result<Arc<Self>, StoreError> {
        let writer = Writer::open(path, options.broadcast_capacity)?;

        Ok(Arc::new(Self {
            writer,
            readers: Readers::new(path),
            options,
        }))
    }

    /// Runs `f` on a read-only connection, which never waits on writes. Writing from `f`
    /// fails: the connection refuses it.
    pub async fn read<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&Tx<'_>) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let store = Arc::clone(self);

        tokio::task::spawn_blocking(move || store.readers.with(|conn| f(&Tx::new(conn))))
            .await
            .map_err(|_| StoreError::Closed)?
    }

    /// Runs `f` in one transaction. If it fails, nothing it did is kept or broadcast;
    /// otherwise the events it appended reach subscribers after the commit.
    pub async fn write<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&Tx<'_>) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let store = Arc::clone(self);

        tokio::task::spawn_blocking(move || {
            store.writer.transaction(|conn| {
                let tx = Tx::new(conn);
                let value = f(&tx)?;

                Ok((value, tx.written.into_inner()))
            })
        })
        .await
        .map_err(|_| StoreError::Closed)?
    }

    /// Subscribes to `session` starting after `after` (0 for everything).
    pub async fn subscribe(
        self: &Arc<Self>,
        session: SessionId,
        after: Seq,
    ) -> Result<Subscription, StoreError> {
        // Subscribe to live events before checking anything, so nothing written from here
        // on can be missed.
        let live = self.writer.subscribe();
        if self
            .read(move |tx| tx.sessions().get(session))
            .await?
            .is_none()
        {
            return Err(StoreError::NotFound(session));
        }

        Ok(Subscription::new(Arc::clone(self), session, after, live))
    }

    pub(crate) fn page_size(&self) -> usize {
        self.options.page_size
    }
}

/// A transaction, reaching each domain's handle. Everything written in one shares one
/// timestamp.
#[derive(Debug)]
pub struct Tx<'c> {
    pub(crate) conn: &'c Connection,
    pub(crate) now: i64,
    /// Events appended so far, broadcast once the transaction commits.
    written: RefCell<Vec<Arc<EventRecord>>>,
}

impl<'c> Tx<'c> {
    fn new(conn: &'c Connection) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);

        Self {
            conn,
            now,
            written: RefCell::new(Vec::new()),
        }
    }

    pub fn sessions(&self) -> Sessions<'_> {
        Sessions(self)
    }

    pub fn inbox(&self) -> Inbox<'_> {
        Inbox(self)
    }

    pub fn providers(&self) -> Providers<'_> {
        Providers(self)
    }

    pub fn models(&self) -> Models<'_> {
        Models(self)
    }

    pub fn projects(&self) -> Projects<'_> {
        Projects(self)
    }

    pub fn grants(&self) -> Grants<'_> {
        Grants(self)
    }

    /// Queues an appended event for broadcast after the commit.
    pub(crate) fn broadcast(&self, record: Arc<EventRecord>) {
        self.written.borrow_mut().push(record);
    }
}
