//! Starting the daemon in the background when a client finds none running.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness_platform::paths::Paths;
use interprocess::local_socket::tokio::Stream;
use tracing::debug;

use crate::{Client, ClientError};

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
            match Client::connect_once(paths).await {
                Ok(stream) => return Ok(stream),
                Err(e) if harness_platform::socket::is_absent(&e) && Instant::now() < deadline => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_millis(200));
                }
                Err(e) if harness_platform::socket::is_absent(&e) => {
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
        let pid = harness_platform::spawn::spawn_detached(
            &self.program,
            &self.args,
            paths,
            &paths.daemon_log(),
        )?;
        debug!(pid, "started daemon");
        Ok(())
    }
}
