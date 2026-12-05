//! The hame daemon: one per machine (per OS user), reached by every client. The binary
//! builds [`Options`] from the environment, [`Daemon::start`]s it, then [`Daemon::serve`]s
//! until told to stop.

mod agent;
mod config;
mod connection;
mod providers;
mod secrets;
mod tools;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use hame_llm::{Connector, LlmError};
use hame_platform::fs::PrivatePath;
use hame_platform::lock::{LockError, SingletonLock};
use hame_platform::paths::Paths;
use hame_platform::socket;
use hame_shell::{SearchPath, Shell};
use hame_store::{Blobs, Store, StoreError};
use interprocess::local_socket::tokio::Listener;
use interprocess::local_socket::tokio::prelude::*;
use tokio::sync::watch;
use tracing::{info, warn};

pub use secrets::SecretStoreKind;

/// What a daemon is configured by, read from the environment by the binary.
#[derive(Debug, Clone)]
pub struct Options {
    pub paths: Paths,
    /// What `~` means in permission rules and workspace paths.
    pub home: PathBuf,
    /// The login shell commands run in; `None` for a shell we don't know.
    pub shell: Option<Shell>,
    /// Where commands find programs: the daemon's `PATH`, from whoever started it.
    pub search_path: SearchPath,
    pub secret_store: SecretStoreKind,
}

#[derive(Debug, thiserror::Error)]
pub enum OptionsError {
    #[error("cannot find your home folder, which `~` in permission rules and workspaces means")]
    NoHome,
    #[error("unknown HAME_SECRET_STORE value `{0}` (use keychain, file or auto)")]
    UnknownSecretStore(String),
}

impl Options {
    /// Options from the process environment: `HOME` (the user profile on Windows), `SHELL`,
    /// `PATH` and `HAME_SECRET_STORE`.
    pub fn from_env(paths: Paths) -> Result<Self, OptionsError> {
        // Falls back to the account's entry on Unix when `HOME` isn't set.
        let home = std::env::home_dir().ok_or(OptionsError::NoHome)?;
        let secret_store = match std::env::var("HAME_SECRET_STORE") {
            Ok(name) => {
                SecretStoreKind::parse(&name).ok_or(OptionsError::UnknownSecretStore(name))?
            }
            Err(_) => SecretStoreKind::Auto,
        };

        Ok(Self {
            paths,
            home,
            shell: std::env::var("SHELL")
                .ok()
                .and_then(|shell| Shell::from_path(&shell)),
            search_path: SearchPath::new(&std::env::var_os("PATH").unwrap_or_default()),
            secret_store,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("a daemon is already running")]
    AlreadyRunning,
    #[error("socket path {0} is too long for this OS (max {max} bytes); set HAME_HOME to a shorter folder", max = hame_platform::socket::MAX_PATH_LEN)]
    SocketPathTooLong(PathBuf),
    #[error("opening the session store: {0}")]
    Store(#[from] StoreError),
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
    pub providers: Arc<providers::ProviderService>,
    pub config: Arc<config::ConfigService>,
    pub agents: Arc<agent::Agents>,
    pub blobs: Blobs,
}

/// A started daemon: the only one for its folders, recovered from the last run and
/// listening, but not yet accepting connections.
#[derive(Debug)]
pub struct Daemon {
    /// Held while the daemon runs: it makes this the only daemon, and makes removing a
    /// socket left by a crashed one safe.
    _lock: SingletonLock,
    listener: Listener,
    shared: Arc<Shared>,
    shutdown: watch::Receiver<bool>,
}

impl Daemon {
    /// Takes the lock, opens the store, recovers what the last run left unfinished and
    /// binds the socket. Only the lock holder may write to the store, and the socket is
    /// bound last, so clients connect once the daemon is ready.
    pub async fn start(options: Options) -> Result<Self, RunError> {
        let paths = &options.paths;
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
        let lock = SingletonLock::acquire(&paths.lock())?;

        // Session history and logs are private: whole conversations end up in them.
        for dir in [&paths.data, &paths.state] {
            dir.create_private_dir()
                .map_err(io_err(format!("creating {}", dir.display())))?;
        }
        let store = Store::open(&paths.database())?;
        let blobs = Blobs::new(paths.blobs());
        // Attachment files are written before the events that refer to them, so a crash can
        // leave files nothing refers to; nothing is writing yet, so they can go.
        let referenced = store.read(|tx| tx.sessions().attachments()).await?;
        let swept = blobs
            .sweep(&referenced)
            .map_err(io_err(format!("sweeping {}", paths.blobs().display())))?;
        if swept > 0 {
            info!(swept, "removed attachment files nothing refers to");
        }

        let (shutdown_tx, shutdown) = watch::channel(false);
        let shared = Arc::new(Shared::new(options, store, blobs, shutdown_tx)?);
        // Turns the last daemon was in the middle of end as interrupted (D73).
        shared.agents.recover().await?;

        let listener = socket_path.bind()?;
        info!(pid = std::process::id(), socket = %socket_path.as_path().display(), "daemon started");

        Ok(Self {
            _lock: lock,
            listener,
            shared,
            shutdown,
        })
    }

    /// Serves connections until `stop` completes or a client calls `daemon.shutdown`.
    pub async fn serve(mut self, stop: impl Future<Output = ()>) {
        tokio::pin!(stop);
        loop {
            tokio::select! {
                accepted = self.listener.accept() => match accepted {
                    Ok(stream) => {
                        tokio::spawn(connection::serve(stream, Arc::clone(&self.shared)));
                    }
                    Err(e) => warn!(error = %e, "accept failed"),
                },
                _ = self.shutdown.changed() => {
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
    }
}

impl Shared {
    /// Wires up the services every connection uses.
    fn new(
        options: Options,
        store: Arc<Store>,
        blobs: Blobs,
        shutdown: watch::Sender<bool>,
    ) -> Result<Self, RunError> {
        let Options {
            paths,
            home,
            shell,
            search_path,
            secret_store,
        } = options;
        let connector = Connector::new().map_err(RunError::Http)?;

        let providers = Arc::new(providers::ProviderService::new(
            store.clone(),
            secret_store.open(&paths),
            connector,
        ));
        let config = config::ConfigService::start(&paths, home.clone(), store.clone());
        let agents = agent::Agents::new(
            store.clone(),
            Arc::new(agent::models::ConfiguredModels {
                config: Arc::clone(&config),
                providers: Arc::clone(&providers),
            }),
            tools::Tools::builtin(Arc::new(tools::FileStates::default()), blobs.clone()),
            Arc::new(agent::gate::ConfiguredGate {
                config: Arc::clone(&config),
                store: store.clone(),
                paths: paths.clone(),
                home,
                shell,
                search_path,
            }),
            agent::LoopOptions::default(),
            paths.results(),
            blobs.clone(),
        );

        Ok(Self {
            started: Instant::now(),
            shutdown,
            owner_uid: paths.runtime.owner_uid(),
            store,
            providers,
            config,
            agents,
            blobs,
        })
    }
}
