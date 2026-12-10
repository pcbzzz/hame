//! The hame daemon: one per machine (per OS user), reached by every client. The binary
//! builds [`Options`] from the environment, [`Daemon::start`]s it, then [`Daemon::serve`]s
//! until told to stop.

mod addresses;
mod agent;
mod commands;
mod config;
mod connection;
mod device;
mod devices;
mod directory;
mod files;
mod git;
mod gossip;
mod images;
mod pairing;
mod project_sync;
mod providers;
mod remote;
mod secrets;
mod sync;
mod tools;
mod tunnel;
mod wire;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hame_llm::{Connector, LlmError};
use hame_platform::fs::PrivatePath;
use hame_platform::lock::{LockError, SingletonLock};
use hame_platform::paths::Paths;
use hame_platform::socket;
use hame_shell::SearchPath;
use hame_store::{Blobs, Store, StoreError};
use interprocess::local_socket::tokio::Listener;
use interprocess::local_socket::tokio::prelude::*;
use tokio::sync::watch;
use tracing::{info, warn};

pub use commands::powershell::{Edition, PowerShellExe};
pub use commands::shell::LoginShell;
pub use pairing::PAIR_ALPN;
pub use remote::{CONTROL_ALPN, Network};
pub use secrets::SecretStoreKind;
pub use sync::SYNC_ALPN;

/// What a daemon is configured by, read from the environment by the binary.
#[derive(Debug, Clone)]
pub struct Options {
    pub paths: Paths,
    /// What `~` means in permission rules and workspace paths.
    pub home: PathBuf,
    /// The shell commands run in; without one there's no Bash tool.
    pub shell: Option<LoginShell>,
    /// PowerShell, on Windows; without it there's no PowerShell tool.
    pub powershell: Option<PowerShellExe>,
    /// Where commands find programs when a session has no snapshot of the user's shell:
    /// the daemon's `PATH`, from whoever started it. A Windows `PATH` isn't a shell's (`;`,
    /// drive letters), so it reads as empty there and wrappers named by path ask.
    pub search_path: SearchPath,
    pub secret_store: SecretStoreKind,
    pub network: Network,
    /// The `hame` binary, started as `hame supervisor` to run commands.
    pub program: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum OptionsError {
    #[error("cannot find your home folder, which `~` in permission rules and workspaces means")]
    NoHome,
    #[error("unknown HAME_SECRET_STORE value `{0}` (use keychain, file or auto)")]
    UnknownSecretStore(String),
    #[error("unknown HAME_NETWORK value `{0}` (use public or local)")]
    UnknownNetwork(String),
    #[error("cannot find the hame binary, which runs the process supervisor: {0}")]
    NoProgram(std::io::Error),
}

impl Options {
    /// Options from the process environment: `HOME` (the user profile on Windows), `SHELL`,
    /// `PATH`, `HAME_SECRET_STORE` and `HAME_NETWORK`, the running binary, and on Windows the Git Bash path
    /// from the global config.
    pub fn from_env(paths: Paths) -> Result<Self, OptionsError> {
        // Falls back to the account's entry on Unix when `HOME` isn't set.
        let home = std::env::home_dir().ok_or(OptionsError::NoHome)?;
        let secret_store = match std::env::var("HAME_SECRET_STORE") {
            Ok(name) => {
                SecretStoreKind::parse(&name).ok_or(OptionsError::UnknownSecretStore(name))?
            }
            Err(_) => SecretStoreKind::Auto,
        };
        let network = match std::env::var("HAME_NETWORK") {
            Ok(name) => Network::parse(&name).ok_or(OptionsError::UnknownNetwork(name))?,
            Err(_) => Network::Public,
        };
        let shell = login_shell(&paths);

        Ok(Self {
            paths,
            home,
            shell,
            powershell: PowerShellExe::find(),
            search_path: SearchPath::new(&std::env::var("PATH").unwrap_or_default()),
            secret_store,
            network,
            program: std::env::current_exe().map_err(OptionsError::NoProgram)?,
        })
    }
}

/// The shell commands run in: `SHELL` or one found on `PATH`.
#[cfg(unix)]
fn login_shell(_paths: &Paths) -> Option<LoginShell> {
    LoginShell::find(
        std::env::var("SHELL").ok().as_deref(),
        &std::env::var_os("PATH").unwrap_or_default(),
    )
}

/// Git Bash, from the global config's path or where it's usually installed. A config that
/// doesn't parse sets no path; the config service reports why.
#[cfg(windows)]
fn login_shell(paths: &Paths) -> Option<LoginShell> {
    let configured = std::fs::read_to_string(paths.config.join("config.toml"))
        .ok()
        .and_then(|text| hame_config::file::ConfigFile::parse(&text).ok())
        .and_then(|parsed| parsed.config.shell.git_bash);

    LoginShell::find(
        configured.as_deref(),
        &std::env::var_os("PATH").unwrap_or_default(),
    )
}

/// How often unused projects' pickers are looked for.
const PICKER_CHECK: Duration = Duration::from_secs(30);

/// How long a stopping daemon waits for its iroh connections' closes to drain.
const CLOSE_GRACE: Duration = Duration::from_millis(250);

/// Drops the pickers of projects unused for the configured time, read each check so a
/// config edit applies without a restart.
async fn drop_unused_pickers(files: Arc<files::FileIndex>, config: Arc<config::ConfigService>) {
    let mut ticks = tokio::time::interval(PICKER_CHECK);
    loop {
        ticks.tick().await;
        let (files, after) = (Arc::clone(&files), config.stop_watching_after());
        let _ = tokio::task::spawn_blocking(move || files.drop_unused(after)).await;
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
    #[error("reading or making this machine's device key: {0}")]
    DeviceKey(secrets::SecretError),
    #[error("starting the iroh endpoint: {0}")]
    Iroh(iroh::endpoint::BindError),
    #[error("loading the device list: {0}")]
    Devices(#[from] devices::LoadError),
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
    pub store: Arc<Store>,
    pub providers: Arc<providers::ProviderService>,
    pub config: Arc<config::ConfigService>,
    pub agents: Arc<agent::Agents>,
    pub commands: Arc<commands::CommandService>,
    pub blobs: Blobs,
    pub files: Arc<files::FileIndex>,
    pub devices: Arc<devices::DeviceService>,
    pub pairing: Arc<pairing::Pairing>,
    pub directory: Arc<directory::Directory>,
    pub project_sync: Arc<project_sync::ProjectSync>,
    pub addresses: addresses::Addresses,
    /// Where the user's other devices connect.
    pub endpoint: iroh::Endpoint,
    pub(crate) mesh: gossip::Mesh,
}

/// A started daemon: the only one for its folders, recovered from the last run and
/// listening, but not yet accepting connections.
#[derive(Debug)]
pub struct Daemon {
    /// Held while the daemon runs: it makes this the only daemon, and makes removing a
    /// socket left by a crashed one safe.
    _lock: SingletonLock,
    listener: Listener,
    tunnels: Listener,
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
        let (socket_path, tunnel_path) = (paths.socket(), paths.tunnel_socket());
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
        if let Err(e) = git::link_helper(&paths.git_helper(), &options.program) {
            warn!("linking {}: {e}", paths.git_helper().display());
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
        let shared = Arc::new(Shared::new(options, store, blobs, shutdown_tx).await?);
        // Turns the last daemon was in the middle of end as interrupted, and their commands
        // are stopped; paused ones continue (D73).
        let interrupted = shared.agents.recover().await?;
        shared.commands.recover(&interrupted).await?;

        let tunnels = tunnel_path.bind()?;
        let listener = socket_path.bind()?;
        info!(pid = std::process::id(), socket = %socket_path.as_path().display(), "daemon started");

        Ok(Self {
            _lock: lock,
            listener,
            tunnels,
            shared,
            shutdown,
        })
    }

    /// Serves connections until `stop` completes or a client calls `daemon.shutdown`.
    pub async fn serve(mut self, stop: impl Future<Output = ()>) {
        tokio::pin!(stop);
        tokio::spawn(remote::serve(Arc::clone(&self.shared)));
        tokio::spawn(sync::run(Arc::clone(&self.shared)));
        tokio::spawn(directory::Directory::run(Arc::clone(&self.shared)));
        loop {
            tokio::select! {
                accepted = self.listener.accept() => match accepted {
                    Ok(stream) => {
                        tokio::spawn(connection::serve(stream, Arc::clone(&self.shared)));
                    }
                    Err(e) => warn!(error = %e, "accept failed"),
                },
                accepted = self.tunnels.accept() => match accepted {
                    Ok(stream) => {
                        tokio::spawn(tunnel::serve(stream, Arc::clone(&self.shared)));
                    }
                    Err(e) => warn!(error = %e, "accepting a tunnel failed"),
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
        let _ = self.shared.mesh.gossip().shutdown().await;
        // A connection closed mid-handshake has no RTT sample, so QUIC keeps it for three
        // PTOs at the initial 333 ms RTT: 3 s (measured 3.0-3.1 s), though the peer already
        // has the close. An established connection on a LAN drains in 1-3 ms.
        let _ = tokio::time::timeout(CLOSE_GRACE, self.shared.endpoint.close()).await;
    }
}

impl Shared {
    /// Wires up the services every connection uses.
    async fn new(
        options: Options,
        store: Arc<Store>,
        blobs: Blobs,
        shutdown: watch::Sender<bool>,
    ) -> Result<Self, RunError> {
        let Options {
            paths,
            home,
            shell,
            powershell,
            search_path,
            secret_store,
            network,
            program,
        } = options;
        let connector = Connector::new().map_err(RunError::Http)?;
        match &shell {
            Some(shell) => info!(shell = %shell.path.display(), "commands run in this shell"),
            None if cfg!(windows) => {
                warn!("no Git Bash found: sessions get no Bash tool");
            }
            None => warn!("no bash or zsh found: sessions get no Bash tool"),
        }
        if let Some(powershell) = &powershell {
            info!(powershell = %powershell.path.display(), "PowerShell commands run in this PowerShell");
        }
        let shells = Arc::new(
            commands::shell::Shells::new(
                shell,
                powershell,
                paths.clone(),
                home.clone(),
                search_path,
            )
            .map_err(io_err("writing the shells' scripts"))?,
        );
        let (wake, mut notices) = tokio::sync::mpsc::unbounded_channel();
        let commands = commands::CommandService::new(
            paths.clone(),
            program,
            store.clone(),
            Arc::clone(&shells),
            wake,
            shutdown.subscribe(),
        );

        let secrets = secret_store.open(&paths);
        let device = device::device_key(&*secrets).map_err(RunError::DeviceKey)?;
        info!(device = %device.public(), "this machine's device key");
        let addresses = addresses::Addresses::load(store.clone()).await?;
        let endpoint = network
            .bind(device.clone(), addresses.lookup())
            .await
            .map_err(RunError::Iroh)?;
        let devices = Arc::new(devices::DeviceService::open(store.clone(), device.clone()).await?);
        let pairing = Arc::new(pairing::Pairing::new(
            endpoint.clone(),
            Arc::clone(&devices),
            addresses.clone(),
        ));
        let providers = Arc::new(providers::ProviderService::new(
            store.clone(),
            secrets,
            connector,
        ));
        let config = config::ConfigService::start(&paths, home.clone(), store.clone());
        let directory = Arc::new(
            directory::Directory::load(
                store.clone(),
                device,
                Arc::clone(&devices),
                Arc::clone(&config),
            )
            .await?,
        );
        let project_sync = Arc::new(project_sync::ProjectSync {
            endpoint: endpoint.clone(),
            store: store.clone(),
            config: Arc::clone(&config),
            directory: Arc::clone(&directory),
            helpers: paths
                .git_helper()
                .parent()
                .expect("in a folder")
                .to_path_buf(),
        });
        let frecency = paths.frecency();
        frecency
            .create_private_dir()
            .map_err(io_err(format!("creating {}", frecency.display())))?;
        let files = Arc::new(files::FileIndex::open(&frecency));
        tokio::spawn(drop_unused_pickers(Arc::clone(&files), Arc::clone(&config)));
        let tools = tools::Tools::builtin(
            Arc::new(tools::FileStates::new(Arc::clone(&files))),
            blobs.clone(),
            Arc::clone(&commands),
            &store,
            Arc::clone(&project_sync),
        );
        let context = Arc::new(agent::context::SessionContext {
            config: Arc::clone(&config),
            shells: Arc::clone(&shells),
            paths: paths.clone(),
            deferred: tools.deferred(),
        });
        let models: Arc<dyn agent::models::ModelSource> =
            Arc::new(agent::models::ConfiguredModels {
                config: Arc::clone(&config),
                providers: Arc::clone(&providers),
            });
        let services = agent::Services {
            reviewer: Arc::new(agent::review::ConfiguredReviewer {
                config: Arc::clone(&config),
                providers: Arc::clone(&providers),
                models: Arc::clone(&models),
            }),
            models,
            tools,
            gate: Arc::new(agent::gate::ConfiguredGate {
                config: Arc::clone(&config),
                store: store.clone(),
                paths: paths.clone(),
                home,
                shells,
            }),
            context,
        };
        let agents = agent::Agents::new(
            store.clone(),
            services,
            agent::LoopOptions::default(),
            &paths,
            blobs.clone(),
        );

        // A background command's notice starts a turn in an idle session.
        let woken = Arc::clone(&agents);
        tokio::spawn(async move {
            while let Some(session) = notices.recv().await {
                woken.wake(session);
            }
        });

        Ok(Self {
            started: Instant::now(),
            devices,
            directory,
            project_sync,
            mesh: gossip::Mesh::new(endpoint.clone()),
            pairing,
            addresses,
            endpoint,
            shutdown,
            store,
            providers,
            config,
            agents,
            commands,
            blobs,
            files,
        })
    }
}
