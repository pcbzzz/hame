//! The process supervisor: a small separate process (`harness supervisor`) that runs every
//! command for the daemon, so commands keep running when the daemon restarts or crashes.
//!
//! It does almost nothing on purpose: start processes (each in its own process group, with
//! stdout and stderr going straight to a file), record when they end, pass on signals, and
//! exit once it has no processes and no daemon connected. See docs/architecture/daemon.md.

pub mod client;
mod process;
mod recover;
mod server;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use harness_platform::lock::{LockError, SingletonLock};
use harness_platform::{fs, socket};
use harness_proto::paths::Paths;
use interprocess::local_socket::tokio::prelude::*;
use tracing::{info, warn};

pub use client::{ClientError, SupervisorClient};

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// How long to stay up with no processes running and no client connected.
    pub idle_timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("a supervisor is already running{}", pid.map(|p| format!(" (pid {p})")).unwrap_or_default())]
    AlreadyRunning { pid: Option<u32> },
    #[error("{0}")]
    Bind(#[from] socket::BindError),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

fn io_err(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> SupervisorError {
    move |source| SupervisorError::Io {
        context: context.into(),
        source,
    }
}

/// Runs the supervisor until it's idle (no processes, no clients) for `idle_timeout`, or
/// receives SIGINT/SIGTERM.
pub async fn run(paths: Paths, options: Options) -> Result<(), SupervisorError> {
    fs::create_private_dir(&paths.runtime).map_err(io_err("creating the runtime folder"))?;
    let lock = SingletonLock::acquire(&paths.supervisor_lock()).map_err(|e| match e {
        LockError::Held { pid } => SupervisorError::AlreadyRunning { pid },
        LockError::Io { path, source } => SupervisorError::Io {
            context: format!("locking {path}"),
            source,
        },
    })?;
    let processes_dir: PathBuf = paths.processes();
    for dir in [&paths.state, &processes_dir] {
        fs::create_private_dir(dir).map_err(io_err(format!("creating {}", dir.display())))?;
    }
    let known = recover::recover(&processes_dir).await;
    let registry = Arc::new(process::Registry::new(processes_dir, known));
    let listener = socket::bind(&paths.supervisor_socket())?;
    let owner_uid = fs::owner_uid(&paths.runtime);
    let connections = Arc::new(AtomicUsize::new(0));
    info!(pid = std::process::id(), "supervisor started");

    let mut idle_since: Option<tokio::time::Instant> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let signals = shutdown_signal();
    tokio::pin!(signals);
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(stream) => {
                    let guard = server::ConnectionGuard::new(&connections);
                    tokio::spawn(server::serve(stream, Arc::clone(&registry), owner_uid, guard));
                }
                Err(e) => warn!(error = %e, "accept failed"),
            },
            _ = tick.tick() => {
                let idle = connections.load(Ordering::SeqCst) == 0 && registry.running() == 0;
                match (idle, idle_since) {
                    (false, _) => idle_since = None,
                    (true, None) => idle_since = Some(tokio::time::Instant::now()),
                    (true, Some(since)) if since.elapsed() >= options.idle_timeout => {
                        info!("idle; exiting");
                        break;
                    }
                    (true, Some(_)) => {}
                }
            }
            _ = &mut signals => {
                info!("stopping on signal; running commands are left to the next supervisor");
                break;
            }
        }
    }
    drop(listener);
    drop(lock);
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
