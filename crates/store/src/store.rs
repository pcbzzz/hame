//! The store handle, the read and write transactions, and [`View`], which reaches each
//! domain's handle from either.

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hame_proto::control::session::{EventRecord, Seq, SessionId};
use rusqlite::{Connection, OptionalExtension, Params};

use crate::StoreError;
use crate::credentials::Credentials;
use crate::db::sql::FromRow;
use crate::db::{Readers, Writer};
use crate::grants::Grants;
use crate::projects::Projects;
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

    /// Runs `f` on a read-only connection. Never waits on writes.
    pub async fn read<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&Read<'_>) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let store = Arc::clone(self);

        tokio::task::spawn_blocking(move || store.readers.with(|conn| f(&Read { conn })))
            .await
            .map_err(|_| StoreError::Closed)?
    }

    /// Runs `f` in one transaction. If it fails, nothing it did is kept or broadcast;
    /// otherwise the events it appended reach subscribers after the commit.
    pub async fn write<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&Write<'_>) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let store = Arc::clone(self);

        tokio::task::spawn_blocking(move || {
            store.writer.transaction(|conn| {
                let write = Write::new(conn);
                let value = f(&write)?;

                Ok((value, write.written.into_inner()))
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
            .read(move |r| r.sessions().get(session))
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

/// A read-only transaction.
#[derive(Debug)]
pub struct Read<'c> {
    conn: &'c Connection,
}

/// A write transaction. Everything written in it shares one timestamp.
#[derive(Debug)]
pub struct Write<'c> {
    conn: &'c Connection,
    pub(crate) now: i64,
    /// Events appended so far, broadcast once the transaction commits.
    written: RefCell<Vec<Arc<EventRecord>>>,
}

impl<'c> Write<'c> {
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

    /// Queues an appended event for broadcast after the commit.
    pub(crate) fn broadcast(&self, record: Arc<EventRecord>) {
        self.written.borrow_mut().push(record);
    }
}

/// Reaches each domain's handle from a transaction. A handle reached from a [`Write`] also
/// has the domain's changes; one reached from a [`Read`] only its queries.
pub trait View: sealed::Tx + Sized {
    fn sessions(&self) -> Sessions<'_, Self> {
        Sessions(self)
    }

    fn inbox(&self) -> Inbox<'_, Self> {
        Inbox(self)
    }

    fn credentials(&self) -> Credentials<'_, Self> {
        Credentials(self)
    }

    fn projects(&self) -> Projects<'_, Self> {
        Projects(self)
    }

    fn grants(&self) -> Grants<'_, Self> {
        Grants(self)
    }
}

impl View for Read<'_> {}
impl View for Write<'_> {}

/// What handles need from a transaction, kept out of the public API.
pub(crate) mod sealed {
    use super::*;

    pub trait Tx {
        fn conn(&self) -> &Connection;

        /// The row of `T`'s table matching `filter` (a `WHERE` clause), if any.
        fn one<T: FromRow>(
            &self,
            filter: &str,
            params: impl Params,
        ) -> Result<Option<T>, StoreError> {
            let sql = format!("SELECT {} FROM {} {filter}", T::COLUMNS, T::TABLE);

            self.conn()
                .prepare_cached(&sql)?
                .query_row(params, T::from_row)
                .optional()
                .map_err(Into::into)
        }

        /// The rows of `T`'s table matching `filter` (`WHERE` and `ORDER BY` clauses).
        fn all<T: FromRow>(&self, filter: &str, params: impl Params) -> Result<Vec<T>, StoreError> {
            let sql = format!("SELECT {} FROM {} {filter}", T::COLUMNS, T::TABLE);
            let mut stmt = self.conn().prepare_cached(&sql)?;
            let rows = stmt.query_map(params, T::from_row)?;

            rows.collect::<Result<_, _>>().map_err(Into::into)
        }
    }

    impl Tx for Read<'_> {
        fn conn(&self) -> &Connection {
            self.conn
        }
    }

    impl Tx for Write<'_> {
        fn conn(&self) -> &Connection {
            self.conn
        }
    }
}
