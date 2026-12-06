//! The daemon's side of the supervisor connection: connect (starting the supervisor when
//! none answers), then typed supervisor calls.

use std::ops::Deref;
use std::path::Path;
use std::time::{Duration, Instant};

use hame_platform::paths::Paths;
use hame_platform::socket::ConnectError;
use hame_platform::spawn::Background;
use hame_proto::rpc::client::{self, Client};
use hame_proto::rpc::frame::FrameError;
use hame_proto::rpc::handshake::Hello;
use hame_proto::supervisor::Supervisor;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the supervisor is not running")]
    NotRunning,
    #[error("could not connect to the supervisor: {0}")]
    Connect(std::io::Error),
    #[error("could not start the supervisor: {0}")]
    Start(std::io::Error),
    #[error("the supervisor didn't start within {0:?}")]
    StartTimedOut(Duration),
    #[error("supervisor: {0}")]
    Rpc(#[from] client::Error),
}

/// A handshaken connection to the supervisor; calls go through the generic RPC client.
#[derive(Debug)]
pub struct SupervisorClient(Client<Supervisor>);

impl SupervisorClient {
    /// Connects to a running supervisor.
    pub async fn connect(paths: &Paths) -> Result<Self, ClientError> {
        let stream = match paths.supervisor_socket().connect().await {
            Ok(stream) => stream,
            Err(ConnectError::Absent) => return Err(ClientError::NotRunning),
            Err(ConnectError::Io(e)) => return Err(ClientError::Connect(e)),
        };
        let hello = Hello::new::<Supervisor>("daemon");

        match Client::connect(stream, &hello).await {
            Ok(client) => Ok(Self(client)),
            // A supervisor that just died can still accept on Windows: its pipe closes a
            // moment after the process is gone (ERROR_NO_DATA, measured 0.7 ms after the
            // daemon saw it die). It isn't running.
            Err(client::Error::Frame(FrameError::Closed | FrameError::Io(_))) => {
                Err(ClientError::NotRunning)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Connects to the running supervisor, first starting `program supervisor` detached if
    /// none answers. Its lock lets exactly one of several started at once run.
    pub async fn connect_or_start(paths: &Paths, program: &Path) -> Result<Self, ClientError> {
        match Self::connect(paths).await {
            Err(ClientError::NotRunning) => {}
            connected => return connected,
        }
        Background::Supervisor
            .start(program, paths)
            .map_err(ClientError::Start)?;

        let deadline = Instant::now() + START_TIMEOUT;
        let mut delay = Duration::from_millis(10);
        loop {
            match Self::connect(paths).await {
                Err(ClientError::NotRunning) if Instant::now() < deadline => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(MAX_RETRY_DELAY);
                }
                Err(ClientError::NotRunning) => {
                    return Err(ClientError::StartTimedOut(START_TIMEOUT));
                }
                connected => return connected,
            }
        }
    }
}

/// How long a started supervisor gets to come up.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest wait between connection attempts while it starts.
const MAX_RETRY_DELAY: Duration = Duration::from_millis(200);

impl Deref for SupervisorClient {
    type Target = Client<Supervisor>;

    fn deref(&self) -> &Client<Supervisor> {
        &self.0
    }
}
