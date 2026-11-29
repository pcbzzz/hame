//! The hame daemon: one per machine (per OS user), reached by every client.
//!
//! Startup order matters:
//! 1. Create the private runtime folder.
//! 2. Take the OS lock on `daemon.lock`. Holding it is what makes this the only daemon, and
//!    what makes it safe to remove a socket left behind by a crashed daemon.
//! 3. Open the session store (only the lock holder may write to it).
//! 4. Bind the socket and serve connections until asked to stop.

mod agent;
mod config;
mod connection;
mod credentials;
pub mod secrets;
mod tools;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use hame_llm::{LlmError, Providers};
use hame_platform::fs::PrivatePath;
use hame_platform::lock::{LockError, SingletonLock};
use hame_platform::paths::Paths;
use hame_platform::socket;
use hame_store::{Blobs, Store, StoreError};
use interprocess::local_socket::tokio::prelude::*;
use tokio::sync::watch;
use tracing::{info, warn};

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("a daemon is already running")]
    AlreadyRunning,
    #[error("socket path {0} is too long for this OS (max {max} bytes); set HAME_HOME to a shorter folder", max = hame_platform::socket::MAX_PATH_LEN)]
    SocketPathTooLong(PathBuf),
    #[error("opening the session store: {0}")]
    Store(#[from] StoreError),
    #[error("opening the secret store: {0}")]
    Secrets(#[from] secrets::SecretError),
    #[error("setting up HTTP: {0}")]
    Http(LlmError),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

pub(crate) fn io_err(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> RunError {
    move |source| RunError::Io {
        context: context.into(),
        source,
    }
}

impl From<LockError> for RunError {
    fn from(e: LockError) -> Self {
        match e {
            LockError::Held => RunError::AlreadyRunning,
            LockError::Io { path, source } => RunError::Io {
                context: format!("locking {}", path.display()),
                source,
            },
        }
    }
}

impl From<socket::BindError> for RunError {
    fn from(e: socket::BindError) -> Self {
        match e {
            socket::BindError::PathTooLong(path) => RunError::SocketPathTooLong(path),
            socket::BindError::Io { context, source } => RunError::Io { context, source },
        }
    }
}

/// State shared by every connection.
#[derive(Debug)]
pub(crate) struct Shared {
    pub started: Instant,
    pub shutdown: watch::Sender<bool>,
    /// The OS user allowed to connect. `None` where peer credentials aren't checked.
    pub owner_uid: Option<u32>,
    pub store: Arc<Store>,
    pub credentials: Arc<credentials::Credentials>,
    pub config: Arc<config::ConfigService>,
    pub agents: Arc<agent::Agents>,
    pub blobs: Blobs,
}

/// Runs the daemon until `stop` completes or a client calls `daemon.shutdown`.
pub async fn run(paths: Paths, stop: impl Future<Output = ()>) -> Result<(), RunError> {
    paths
        .runtime
        .create_private_dir()
        .map_err(io_err(format!("creating {}", paths.runtime.display())))?;
    let socket_path = paths.socket();
    if !socket_path.fits() {
        return Err(RunError::SocketPathTooLong(
            socket_path.as_path().to_path_buf(),
        ));
    }
    let _lock = SingletonLock::acquire(&paths.lock())?;
    // Session history and logs are private: whole conversations end up in them.
    for dir in [&paths.data, &paths.state] {
        dir.create_private_dir()
            .map_err(io_err(format!("creating {}", dir.display())))?;
    }
    let store = Store::open(&paths.database())?;
    // Attachment files are written before the events that refer to them, so a crash can
    // leave files nothing refers to; nothing is writing yet, so they can go.
    let blobs = Blobs::new(paths.blobs());
    let referenced = store.read(|tx| tx.sessions().attachments()).await?;
    let swept = blobs
        .sweep(&referenced)
        .map_err(io_err(format!("sweeping {}", paths.blobs().display())))?;
    if swept > 0 {
        tracing::info!(swept, "removed attachment files nothing refers to");
    }
    let secrets = secrets::open(&paths)?;
    let listener = socket_path.bind()?;

    // `HAME_ANTHROPIC_BASE_URL` points Anthropic requests elsewhere (for tests).
    let anthropic_url = std::env::var("HAME_ANTHROPIC_BASE_URL")
        .unwrap_or_else(|_| hame_llm::anthropic::DEFAULT_BASE_URL.to_string());
    let providers = Providers::new(anthropic_url).map_err(RunError::Http)?;
    let credentials = Arc::new(credentials::Credentials::new(
        store.clone(),
        secrets,
        providers,
    ));
    let config = config::ConfigService::start(&paths, store.clone());
    let agents = agent::Agents::new(
        store.clone(),
        Arc::new(agent::models::ConfiguredModels {
            config: Arc::clone(&config),
            credentials: Arc::clone(&credentials),
        }),
        tools::Tools::builtin(Arc::new(tools::FileStates::default()), blobs.clone()),
        Arc::new(agent::gate::ConfiguredGate {
            config: Arc::clone(&config),
            store: store.clone(),
            paths: paths.clone(),
            home: std::env::var_os("HOME").map_or_else(|| "/".into(), Into::into),
            shell: std::env::var("SHELL")
                .ok()
                .and_then(|shell| hame_shell::Shell::from_path(&shell)),
            search_path: hame_shell::SearchPath::new(&std::env::var_os("PATH").unwrap_or_default()),
        }),
        agent::LoopOptions::default(),
        paths.results(),
        blobs.clone(),
    );
    // Turns the last daemon was in the middle of end as interrupted (D73).
    agents.recover().await?;

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let shared = Arc::new(Shared {
        started: Instant::now(),
        shutdown: shutdown_tx,
        owner_uid: paths.runtime.owner_uid(),
        credentials,
        config,
        agents,
        store,
        blobs,
    });
    info!(pid = std::process::id(), socket = %socket_path.as_path().display(), "daemon started");

    tokio::pin!(stop);
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(stream) => {
                    let shared = Arc::clone(&shared);
                    tokio::spawn(connection::serve(stream, shared));
                }
                Err(e) => warn!(error = %e, "accept failed"),
            },
            _ = shutdown_rx.changed() => {
                info!("shutdown requested by a client");
                break;
            }
            () = &mut stop => {
                info!("shutdown requested");
                break;
            }
        }
    }

    info!("daemon stopping");
    Ok(())
}
