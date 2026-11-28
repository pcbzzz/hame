//! The harness daemon: one per machine (per OS user), reached by every client.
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

use harness_platform::fs::PrivatePath;
use harness_platform::lock::{LockError, SingletonLock};
use harness_platform::paths::Paths;
use harness_platform::socket;
use harness_store::{Store, StoreError};
use interprocess::local_socket::tokio::prelude::*;
use tokio::sync::watch;
use tracing::{info, warn};

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("a daemon is already running{}", pid.map(|p| format!(" (pid {p})")).unwrap_or_default())]
    AlreadyRunning { pid: Option<u32> },
    #[error("socket path {0} is too long for this OS (max {max} bytes); set HARNESS_HOME to a shorter folder", max = harness_platform::socket::MAX_PATH_LEN)]
    SocketPathTooLong(PathBuf),
    #[error("opening the session store: {0}")]
    Store(#[from] StoreError),
    #[error("opening the secret store: {0}")]
    Secrets(#[from] secrets::SecretError),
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
            LockError::Held { pid } => RunError::AlreadyRunning { pid },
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
    pub store: Store,
    pub credentials: Arc<credentials::Credentials>,
    pub config: Arc<config::ConfigService>,
    pub agents: Arc<agent::Agents>,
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
    let secrets = secrets::open(&paths)?;
    let listener = socket_path.bind()?;

    let credentials = Arc::new(credentials::Credentials::new(store.clone(), secrets));
    let config = config::ConfigService::start(&paths, store.clone());
    let agents = agent::Agents::new(
        store.clone(),
        Arc::new(agent::models::ConfiguredModels {
            config: Arc::clone(&config),
            credentials: Arc::clone(&credentials),
        }),
        tools::Tools::builtin(Arc::new(tools::FileStates::default())),
        Arc::new(agent::gate::ConfiguredGate {
            config: Arc::clone(&config),
            store: store.clone(),
            paths: paths.clone(),
            home: std::env::var_os("HOME").map_or_else(|| "/".into(), Into::into),
            shell: std::env::var("SHELL")
                .ok()
                .and_then(|shell| harness_shell::Shell::from_path(&shell)),
            search_path: harness_shell::SearchPath::new(
                &std::env::var_os("PATH").unwrap_or_default(),
            ),
        }),
        agent::LoopOptions::default(),
        paths.results(),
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
