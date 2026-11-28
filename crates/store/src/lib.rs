//! SQLite event store for harness sessions.
//!
//! - One database per daemon, in WAL mode.
//! - One writer thread assigns each session's gapless `seq` and commits events together
//!   with the derived `sessions` table.
//! - Reads use a small pool of read-only connections and never wait on writes.
//! - Subscriptions deliver stored history, then `CaughtUp`, then live events, with no gaps
//!   or duplicates.
//!
//! See docs/architecture/event-log.md.

mod credentials;
mod projects;
mod read;
mod schema;
mod subscription;
mod writer;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use harness_proto::control::config::ProjectInfo;
use harness_proto::control::credential::{CredentialId, CredentialInfo};
use harness_proto::control::session::{
    EventDecodeError, EventRecord, InboxItem, InputId, Seq, SessionEvent, SessionId, SessionInfo,
};
use harness_proto::rpc::message::{ErrorBody, ErrorCode};
use rusqlite::Connection;
use tokio::sync::{broadcast, mpsc, oneshot};

pub use read::Grant;
pub use schema::SCHEMA_VERSION;
pub use subscription::{Item, Subscription};
pub use writer::Written;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("session {0} not found")]
    NotFound(SessionId),
    #[error("credential {0} not found")]
    CredentialNotFound(String),
    #[error("project {0} isn't added")]
    ProjectNotFound(String),
    /// The inbox item was already delivered or cancelled (or never existed).
    #[error("message {0} is no longer waiting")]
    InputNotWaiting(InputId),
    #[error("invalid event: {0}")]
    InvalidEvent(String),
    #[error(
        "the database was written by a newer harness (schema {found}, this build supports {supported})"
    )]
    NewerSchema { found: u32, supported: u32 },
    #[error("stored event could not be read: {0}")]
    Decode(#[from] EventDecodeError),
    #[error("database is corrupt: {0}")]
    Corrupt(String),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("could not create {path}: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the store has shut down")]
    Closed,
}

/// How a store error reaches a client: the code says what kind of failure it is, the
/// message is the error's own.
impl From<StoreError> for ErrorBody {
    fn from(error: StoreError) -> ErrorBody {
        let code = match &error {
            StoreError::NotFound(_)
            | StoreError::CredentialNotFound(_)
            | StoreError::ProjectNotFound(_) => ErrorCode::NotFound,
            StoreError::InputNotWaiting(_) | StoreError::InvalidEvent(_) => {
                ErrorCode::InvalidParams
            }
            StoreError::Closed => ErrorCode::ShuttingDown,
            StoreError::NewerSchema { .. }
            | StoreError::Decode(_)
            | StoreError::Corrupt(_)
            | StoreError::Sqlite(_)
            | StoreError::CreateDir { .. } => {
                tracing::warn!(%error, "store error");
                ErrorCode::Internal
            }
        };

        ErrorBody::new(code, error.to_string())
    }
}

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

/// A handle to the store. Cheap to clone; the writer thread stops when the last handle is
/// dropped.
#[derive(Debug, Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    commands: mpsc::Sender<writer::Command>,
    readers: read::Readers,
    events: broadcast::Sender<Arc<EventRecord>>,
    options: StoreOptions,
}

impl Store {
    /// Opens (creating if needed) the database at `path` and applies migrations.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        Self::open_with(path, StoreOptions::default())
    }

    pub fn open_with(path: &Path, options: StoreOptions) -> Result<Self, StoreError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|source| StoreError::CreateDir {
                path: dir.to_path_buf(),
                source,
            })?;
        }
        let mut conn = Connection::open(path)?;
        schema::configure_writer(&conn)?;
        schema::migrate(&mut conn)?;

        let (commands, receiver) = mpsc::channel(256);
        let (events, _) = broadcast::channel(options.broadcast_capacity.max(1));
        let writer_events = events.clone();
        std::thread::Builder::new()
            .name("harness-store-writer".into())
            .spawn(move || writer::run(conn, receiver, writer_events))
            .map_err(|source| StoreError::CreateDir {
                path: path.to_path_buf(),
                source,
            })?;

        Ok(Self {
            inner: Arc::new(Inner {
                commands,
                readers: read::Readers::new(path.to_path_buf()),
                events,
                options,
            }),
        })
    }

    pub(crate) fn page_size(&self) -> usize {
        self.inner.options.page_size.max(1)
    }

    /// Creates a session; its first event (`seq` 1) is `session.created`.
    pub async fn create_session(
        &self,
        title: Option<String>,
        working_dir: String,
    ) -> Result<Written, StoreError> {
        self.write(|reply| writer::Command::CreateSession {
            title,
            working_dir,
            reply,
        })
        .await
    }

    /// Appends an event to a session. Returns the session as it is afterwards; the record
    /// is `None` when the event would change nothing (e.g. archiving an archived session).
    pub async fn append(
        &self,
        session: SessionId,
        event: SessionEvent,
    ) -> Result<Written, StoreError> {
        self.write(|reply| writer::Command::Append {
            session,
            event,
            reply,
        })
        .await
    }

    /// Delivers a waiting inbox item into the conversation (`input.delivered`, with its
    /// current text and mode). Fails with [`StoreError::InputNotWaiting`] if it was
    /// cancelled or delivered meanwhile.
    pub async fn deliver(&self, session: SessionId, id: InputId) -> Result<Written, StoreError> {
        self.write(|reply| writer::Command::Deliver { session, id, reply })
            .await
    }

    /// Stores "don't ask again" grants (duplicates are ignored).
    pub async fn add_grants(&self, grants: Vec<Grant>) -> Result<(), StoreError> {
        let (reply, result) = oneshot::channel();
        self.inner
            .commands
            .send(writer::Command::Grant { grants, reply })
            .await
            .map_err(|_| StoreError::Closed)?;
        result.await.map_err(|_| StoreError::Closed)?
    }

    /// The grants for a session and its project and workspace folders.
    pub async fn grants(
        &self,
        session: SessionId,
        folders: Vec<String>,
    ) -> Result<Vec<Grant>, StoreError> {
        self.read(move |conn| read::grants(conn, session, &folders))
            .await
    }

    /// The messages waiting in a session's inbox, oldest first.
    pub async fn inbox(&self, session: SessionId) -> Result<Vec<InboxItem>, StoreError> {
        self.read(move |conn| read::inbox(conn, session)).await
    }

    async fn write(
        &self,
        command: impl FnOnce(writer::Reply) -> writer::Command,
    ) -> Result<Written, StoreError> {
        let (reply, result) = oneshot::channel();
        self.inner
            .commands
            .send(command(reply))
            .await
            .map_err(|_| StoreError::Closed)?;
        result.await.map_err(|_| StoreError::Closed)?
    }

    /// Records a credential's metadata and returns it with its new id. The first
    /// credential for a provider becomes its default.
    pub async fn add_credential(
        &self,
        provider: String,
        label: Option<String>,
        hint: String,
    ) -> Result<CredentialInfo, StoreError> {
        self.credential_write(|reply| credentials::Command::Add {
            provider,
            label,
            hint,
            reply,
        })
        .await
    }

    /// Removes a credential's metadata, promoting another default if needed.
    pub async fn remove_credential(&self, id: CredentialId) -> Result<CredentialInfo, StoreError> {
        self.credential_write(|reply| credentials::Command::Remove { id, reply })
            .await
    }

    pub async fn set_default_credential(
        &self,
        id: CredentialId,
    ) -> Result<CredentialInfo, StoreError> {
        self.credential_write(|reply| credentials::Command::SetDefault { id, reply })
            .await
    }

    pub async fn list_credentials(&self) -> Result<Vec<CredentialInfo>, StoreError> {
        self.read(credentials::list).await
    }

    pub async fn credential(&self, id: CredentialId) -> Result<Option<CredentialInfo>, StoreError> {
        self.read(move |conn| credentials::get(conn, &id)).await
    }

    /// Adds (trusts) a project by canonical path. Adding one already there is a no-op.
    pub async fn add_project(&self, path: String) -> Result<ProjectInfo, StoreError> {
        self.project_write(|reply| projects::Command::Add { path, reply })
            .await
    }

    /// Removes (stops trusting) a project.
    pub async fn remove_project(&self, path: String) -> Result<ProjectInfo, StoreError> {
        self.project_write(|reply| projects::Command::Remove { path, reply })
            .await
    }

    /// Trusted projects, by path.
    pub async fn list_projects(&self) -> Result<Vec<ProjectInfo>, StoreError> {
        self.read(projects::list).await
    }

    async fn project_write(
        &self,
        command: impl FnOnce(projects::Reply) -> projects::Command,
    ) -> Result<ProjectInfo, StoreError> {
        let (reply, result) = oneshot::channel();
        self.inner
            .commands
            .send(writer::Command::Project(command(reply)))
            .await
            .map_err(|_| StoreError::Closed)?;
        result.await.map_err(|_| StoreError::Closed)?
    }

    async fn credential_write(
        &self,
        command: impl FnOnce(credentials::Reply) -> credentials::Command,
    ) -> Result<CredentialInfo, StoreError> {
        let (reply, result) = oneshot::channel();
        self.inner
            .commands
            .send(writer::Command::Credential(command(reply)))
            .await
            .map_err(|_| StoreError::Closed)?;
        result.await.map_err(|_| StoreError::Closed)?
    }

    pub async fn session(&self, id: SessionId) -> Result<Option<SessionInfo>, StoreError> {
        self.read(move |conn| read::session(conn, id)).await
    }

    /// Sessions, newest first.
    pub async fn list_sessions(
        &self,
        include_archived: bool,
    ) -> Result<Vec<SessionInfo>, StoreError> {
        self.read(move |conn| read::list_sessions(conn, include_archived))
            .await
    }

    /// Stored events of `session` with `seq > after`, oldest first, at most `limit`.
    pub async fn events_after(
        &self,
        session: SessionId,
        after: Seq,
        limit: usize,
    ) -> Result<Vec<EventRecord>, StoreError> {
        self.read(move |conn| read::events_after(conn, session, after, limit))
            .await
    }

    /// Subscribes to `session` starting after `after` (0 for everything).
    pub async fn subscribe(
        &self,
        session: SessionId,
        after: Seq,
    ) -> Result<Subscription, StoreError> {
        // Subscribe to live events before checking anything, so nothing written from here
        // on can be missed.
        let live = self.inner.events.subscribe();
        if self.session(session).await?.is_none() {
            return Err(StoreError::NotFound(session));
        }
        Ok(Subscription::new(self.clone(), session, after, live))
    }

    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || inner.readers.with(f))
            .await
            .map_err(|_| StoreError::Closed)?
    }
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
