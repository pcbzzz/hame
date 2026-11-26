//! The harness daemon: one per machine (per OS user), reached by every client.
//!
//! Startup order matters:
//! 1. Create the private runtime folder.
//! 2. Take the OS lock on `daemon.lock`. Holding it is what makes this the only daemon, and
//!    what makes it safe to remove a socket left behind by a crashed daemon.
//! 3. Open the session store (only the lock holder may write to it).
//! 4. Bind the socket and serve connections until asked to stop.

mod connection;
mod credentials;
mod lock;
pub mod secrets;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use harness_proto::paths::{self, Paths};
use harness_store::{Store, StoreError};
use interprocess::local_socket::{ListenerOptions, tokio::prelude::*};
use tokio::sync::watch;
use tracing::{info, warn};

pub use lock::DaemonLock;

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("a daemon is already running{}", pid.map(|p| format!(" (pid {p})")).unwrap_or_default())]
    AlreadyRunning { pid: Option<u32> },
    #[error("socket path {0} is too long for this OS (max {max} bytes); set HARNESS_HOME to a shorter folder", max = paths::MAX_SOCKET_PATH_LEN)]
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

/// State shared by every connection.
#[derive(Debug)]
pub(crate) struct Shared {
    pub started: Instant,
    pub shutdown: watch::Sender<bool>,
    /// The OS user allowed to connect. `None` where peer credentials aren't checked.
    pub owner_uid: Option<u32>,
    pub store: Store,
    pub credentials: credentials::Credentials,
}

/// Runs the daemon until it receives SIGINT/SIGTERM or a `daemon.shutdown` call.
pub async fn run(paths: Paths) -> Result<(), RunError> {
    lock::create_private_dir(&paths.runtime)?;
    let socket_path = paths.socket();
    if !paths::socket_path_fits(&socket_path) {
        return Err(RunError::SocketPathTooLong(socket_path));
    }
    let lock = DaemonLock::acquire(&paths.lock())?;
    // Session history and logs are private: whole conversations end up in them.
    lock::create_private_dir(&paths.data)?;
    lock::create_private_dir(&paths.state)?;
    let store = Store::open(&paths.database())?;
    let secrets = secrets::open(&paths)?;

    // We hold the lock, so any socket file here belongs to a daemon that died.
    match std::fs::remove_file(&socket_path) {
        Ok(()) => info!(path = %socket_path.display(), "removed stale socket"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_err("removing stale socket")(e)),
    }

    let name = socket_name(&paths).map_err(io_err("building socket name"))?;
    let listener = ListenerOptions::new()
        .name(name)
        .reclaim_name(true)
        .create_tokio()
        .map_err(io_err(format!("binding {}", socket_path.display())))?;
    lock::make_private_file(&socket_path)?;

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let shared = Arc::new(Shared {
        started: Instant::now(),
        shutdown: shutdown_tx,
        owner_uid: lock::owner_uid(&paths.runtime),
        credentials: credentials::Credentials::new(store.clone(), secrets),
        store,
    });
    info!(pid = std::process::id(), socket = %socket_path.display(), "daemon started");

    let signals = shutdown_signal();
    tokio::pin!(signals);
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
            _ = &mut signals => {
                info!("shutdown requested by signal");
                break;
            }
        }
    }

    // Dropping the listener removes the socket file; then the lock is released.
    drop(listener);
    drop(lock);
    info!("daemon stopped");
    Ok(())
}

/// The local socket name for a layout: the socket file on Unix, a named pipe on Windows.
#[cfg(unix)]
fn socket_name(paths: &Paths) -> std::io::Result<interprocess::local_socket::Name<'static>> {
    use interprocess::local_socket::GenericFilePath;
    paths
        .socket()
        .to_fs_name::<GenericFilePath>()
        .map(|n| n.into_owned())
}

#[cfg(windows)]
fn socket_name(paths: &Paths) -> std::io::Result<interprocess::local_socket::Name<'static>> {
    use interprocess::local_socket::GenericNamespaced;
    paths
        .pipe_name()
        .to_ns_name::<GenericNamespaced>()
        .map(|n| n.into_owned())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(e) => {
                warn!(error = %e, "cannot listen for SIGTERM");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
