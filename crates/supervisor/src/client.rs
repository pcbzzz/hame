//! The daemon's side of the supervisor connection: connect, then typed supervisor calls.

use harness_platform::paths::Paths;
use harness_platform::socket::ConnectError;
use harness_proto::rpc::client::{self, Subscription};
use harness_proto::rpc::frame::FrameError;
use harness_proto::rpc::handshake::{Hello, Rejected, Welcome};
use harness_proto::rpc::message::ErrorBody;
use harness_proto::rpc::{Method, Streaming};
use harness_proto::supervisor::Supervisor;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the supervisor is not running")]
    NotRunning,
    #[error("could not connect to the supervisor: {0}")]
    Connect(std::io::Error),
    #[error("the supervisor refused the connection: {}", .0.message)]
    Rejected(Rejected),
    #[error("the supervisor did not answer the handshake in time")]
    HandshakeTimedOut,
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the supervisor returned an error: {0}")]
    Supervisor(ErrorBody),
    #[error("lost the connection to the supervisor")]
    Disconnected,
}

impl From<client::Error> for ClientError {
    fn from(error: client::Error) -> Self {
        match error {
            client::Error::Rejected(rejected) => ClientError::Rejected(rejected),
            client::Error::HandshakeTimedOut => ClientError::HandshakeTimedOut,
            client::Error::Frame(e) => ClientError::Frame(e),
            client::Error::Remote(e) => ClientError::Supervisor(e),
            client::Error::Disconnected => ClientError::Disconnected,
        }
    }
}

/// A handshaken connection to the supervisor.
#[derive(Debug)]
pub struct SupervisorClient(client::Client<Supervisor>);

impl SupervisorClient {
    /// Connects to a running supervisor.
    pub async fn connect(paths: &Paths) -> Result<Self, ClientError> {
        let stream = match paths.supervisor_socket().connect().await {
            Ok(stream) => stream,
            Err(ConnectError::Absent) => return Err(ClientError::NotRunning),
            Err(ConnectError::Io(e)) => return Err(ClientError::Connect(e)),
        };
        let hello = Hello::new::<Supervisor>("daemon");

        Ok(Self(client::Client::connect(stream, &hello).await?))
    }

    /// What the supervisor said during the handshake, including its pid.
    pub fn welcome(&self) -> &Welcome {
        self.0.welcome()
    }

    /// Calls a supervisor method and waits for its output.
    pub async fn call<M: Method<Service = Supervisor>>(
        &self,
        method: M,
    ) -> Result<M::Output, ClientError> {
        Ok(self.0.call(method).await?)
    }

    /// Calls a streaming supervisor method, like watching for exits. Dropping the stream
    /// cancels it.
    pub async fn stream<M: Streaming<Service = Supervisor>>(
        &self,
        method: M,
    ) -> Result<Subscription<M::Item>, ClientError> {
        Ok(self.0.stream(method).await?)
    }
}
