//! The daemon's side of the supervisor connection: connect, then typed supervisor calls.

use std::ops::Deref;

use hame_platform::paths::Paths;
use hame_platform::socket::ConnectError;
use hame_proto::rpc::client::{self, Client};
use hame_proto::rpc::handshake::Hello;
use hame_proto::supervisor::Supervisor;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the supervisor is not running")]
    NotRunning,
    #[error("could not connect to the supervisor: {0}")]
    Connect(std::io::Error),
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

        Ok(Self(Client::connect(stream, &hello).await?))
    }
}

impl Deref for SupervisorClient {
    type Target = Client<Supervisor>;

    fn deref(&self) -> &Client<Supervisor> {
        &self.0
    }
}
