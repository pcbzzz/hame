//! Starting the daemon in the background when a client finds none running.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use harness_proto::paths::Paths;
use interprocess::local_socket::tokio::Stream;
use tracing::debug;

use crate::{ClientError, connect_once, daemon_absent};

/// How to start the daemon: normally the `harness` binary itself with `daemon` as argument.
#[derive(Debug, Clone)]
pub struct AutoStart {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// How long to keep trying to connect after starting it.
    pub timeout: Duration,
}

impl AutoStart {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: vec!["daemon".into()],
            timeout: Duration::from_secs(5),
        }
    }

    /// Starts the daemon detached, then retries connecting with backoff.
    ///
    /// If several clients do this at once, the daemon's lock lets exactly one start; the
    /// others exit with "already running" and every client connects to the winner.
    pub(crate) async fn start_and_connect(&self, paths: &Paths) -> Result<Stream, ClientError> {
        let log = paths.daemon_log();
        self.spawn_detached(paths)
            .map_err(|source| ClientError::StartFailed {
                log: log.clone(),
                source,
            })?;

        let deadline = Instant::now() + self.timeout;
        let mut delay = Duration::from_millis(10);
        loop {
            match connect_once(paths).await {
                Ok(stream) => return Ok(stream),
                Err(e) if daemon_absent(&e) && Instant::now() < deadline => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_millis(200));
                }
                Err(e) if daemon_absent(&e) => {
                    return Err(ClientError::StartTimedOut {
                        log,
                        timeout: self.timeout,
                    });
                }
                Err(e) => return Err(ClientError::Connect(e)),
            }
        }
    }

    fn spawn_detached(&self, paths: &Paths) -> std::io::Result<()> {
        std::fs::create_dir_all(&paths.state)?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(paths.daemon_log())?;
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        detach(&mut command);
        let mut child = command.spawn()?;
        debug!(pid = child.id(), "started daemon");
        // Reap the child if it exits while we're still running (e.g. "already running"), so
        // long-lived clients don't collect zombie processes.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

/// Puts the daemon in its own process group so it isn't killed with the client's terminal.
#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}
