//! Starting the daemon in the background when a client finds none running.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness_platform::paths::Paths;
use harness_platform::socket::ConnectError;
use interprocess::local_socket::tokio::Stream;
use tracing::debug;

use crate::ClientError;

/// How long a started daemon gets to come up.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest wait between connection attempts while it starts.
const MAX_RETRY_DELAY: Duration = Duration::from_millis(200);

/// Starts the daemon when none is running: `program daemon`, normally the `harness` binary
/// itself.
#[derive(Debug, Clone)]
pub struct AutoStart {
    pub program: PathBuf,
}

impl AutoStart {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// Starts the daemon detached, then retries connecting with backoff.
    ///
    /// If several clients do this at once, the daemon's lock lets exactly one start; the
    /// others exit with "already running" and every client connects to the winner.
    pub(crate) async fn start_and_connect(&self, paths: &Paths) -> Result<Stream, ClientError> {
        let log = paths.daemon_log();
        let pid =
            harness_platform::spawn::start_daemon(&self.program, paths).map_err(|source| {
                ClientError::StartFailed {
                    log: log.clone(),
                    source,
                }
            })?;
        debug!(pid, "started daemon");

        let deadline = Instant::now() + START_TIMEOUT;
        let mut delay = Duration::from_millis(10);
        loop {
            match paths.socket().connect().await {
                Ok(stream) => return Ok(stream),
                Err(ConnectError::Absent) if Instant::now() < deadline => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(MAX_RETRY_DELAY);
                }
                Err(ConnectError::Absent) => {
                    return Err(ClientError::StartTimedOut {
                        log,
                        timeout: START_TIMEOUT,
                    });
                }
                Err(ConnectError::Io(e)) => return Err(ClientError::Connect(e)),
            }
        }
    }
}
