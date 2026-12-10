//! The store handle, and the transaction every domain handle works in.

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hame_proto::control::session::{EventRecord, Seq, SessionId};
use rusqlite::Connection;

use crate::StoreError;
use crate::commands::Commands;
use crate::db::{Readers, Writer};
use crate::devices::{DeviceOps, NodeAddresses, NodeSnapshots};
use crate::grants::Grants;
use crate::models::Models;
use crate::projects::Projects;
use crate::providers::Providers;
use crate::sessions::Sessions;
use crate::sessions::inbox::Inbox;
use crate::sessions::subscription::Subscription;
use crate::sessions::tasks::TaskLists;

/// Tuning knobs, mainly so tests can force edge cases.
#[derive(Debug, Clone, Copy)]
pub struct StoreOptions {
    /// How many live events a slow subscriber can fall behind before it refills from the
    /// database.
    pub broadcast_capacity: usize,
    /// The payload bytes in a page of history: a new subscription's newest page, and each
    /// page fetched backward. A page always holds at least one event.
    pub page_bytes: usize,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            broadcast_capacity: 1024,
            // Measured on 175k events of 32 local Claude Code sessions, a similar shape of
            // log: the newest 128 KiB held a median of 59 events (10th percentile 17), more
            // than a screen of history.
            page_bytes: 128 * 1024,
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

    /// Subscribes to `session`: the newest page of events after `after`, then live events.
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

    /// The page of `session`'s events just before `before`, newest first, going back no
    /// further than `until` (exclusive; 0 for the start).
    pub async fn history(
        self: &Arc<Self>,
        session: SessionId,
        before: Seq,
        until: Seq,
    ) -> Result<Vec<EventRecord>, StoreError> {
        let budget = self.options.page_bytes;

        self.read(move |tx| {
            if tx.sessions().get(session)?.is_none() {
                return Err(StoreError::NotFound(session));
            }

            tx.sessions().page(session, until, Some(before), budget)
        })
        .await
    }

    pub(crate) fn page_bytes(&self) -> usize {
        self.options.page_bytes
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

    pub fn tasks(&self) -> TaskLists<'_> {
        TaskLists(self)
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

    pub fn device_ops(&self) -> DeviceOps<'_> {
        DeviceOps(self)
    }

    pub fn node_addresses(&self) -> NodeAddresses<'_> {
        NodeAddresses(self)
    }

    pub fn node_snapshots(&self) -> NodeSnapshots<'_> {
        NodeSnapshots(self)
    }

    pub fn grants(&self) -> Grants<'_> {
        Grants(self)
    }

    pub fn commands(&self) -> Commands<'_> {
        Commands(self)
    }

    /// Queues an appended event for broadcast after the commit.
    pub(crate) fn broadcast(&self, record: Arc<EventRecord>) {
        self.written.borrow_mut().push(record);
    }
}
