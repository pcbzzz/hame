//! Client library for the harness daemon: connect (starting the daemon if needed), then make
//! typed control calls with [`Client::call`] and [`Client::stream`].

mod spawn;

use std::path::PathBuf;
use std::time::Duration;

use harness_platform::paths::Paths;
use harness_proto::control::Control;
use harness_proto::rpc::client;
use harness_proto::rpc::frame::FrameError;
use harness_proto::rpc::handshake::{Hello, Rejected, Welcome};
use harness_proto::rpc::message::ErrorBody;
use harness_proto::rpc::{Method, Service, Streaming};
use interprocess::local_socket::tokio::Stream;

pub use harness_proto::rpc::client::Subscription;
pub use spawn::AutoStart;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the daemon is not running")]
    NotRunning,
    #[error("could not start the daemon: {source} (see {log})", log = log.display())]
    StartFailed {
        log: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the daemon did not come up within {timeout:?} (see {log})", log = log.display())]
    StartTimedOut { log: PathBuf, timeout: Duration },
    #[error("could not connect to the daemon: {0}")]
    Connect(std::io::Error),
    #[error("the daemon refused the connection: {}", .0.message)]
    Rejected(Rejected),
    #[error("the daemon did not answer the handshake in time")]
    HandshakeTimedOut,
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the daemon returned an error: {0}")]
    Daemon(ErrorBody),
    #[error("lost the connection to the daemon")]
    Disconnected,
}

impl From<client::Error> for ClientError {
    fn from(error: client::Error) -> Self {
        match error {
            client::Error::Rejected(rejected) => ClientError::Rejected(rejected),
            client::Error::HandshakeTimedOut => ClientError::HandshakeTimedOut,
            client::Error::Frame(e) => ClientError::Frame(e),
            client::Error::Remote(e) => ClientError::Daemon(e),
            client::Error::Disconnected => ClientError::Disconnected,
        }
    }
}

/// How to connect.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub paths: Paths,
    /// What kind of client this is, e.g. "cli" or "tui". Shown in daemon logs.
    pub client_kind: String,
    /// Start the daemon if it isn't running. `None` fails with [`ClientError::NotRunning`].
    pub auto_start: Option<AutoStart>,
    /// Protocol versions to offer. Defaults to everything this build speaks.
    pub protocol_versions: Vec<u32>,
}

impl ConnectOptions {
    pub fn new(paths: Paths, client_kind: impl Into<String>) -> Self {
        Self {
            paths,
            client_kind: client_kind.into(),
            auto_start: None,
            protocol_versions: Control::VERSIONS.to_vec(),
        }
    }

    pub fn auto_start(mut self, auto_start: AutoStart) -> Self {
        self.auto_start = Some(auto_start);
        self
    }
}

/// A handshaken connection to the daemon.
#[derive(Debug)]
pub struct Client(client::Client<Control>);

impl Client {
    /// Connects to the daemon, starting it first if allowed and needed.
    pub async fn connect(options: ConnectOptions) -> Result<Self, ClientError> {
        let stream = match Self::connect_once(&options.paths).await {
            Ok(stream) => stream,
            Err(e) if harness_platform::socket::is_absent(&e) => {
                let Some(auto_start) = &options.auto_start else {
                    return Err(ClientError::NotRunning);
                };

                auto_start.start_and_connect(&options.paths).await?
            }
            Err(e) => return Err(ClientError::Connect(e)),
        };
        let mut hello = Hello::new::<Control>(options.client_kind);
        hello.protocol_versions = options.protocol_versions;

        Ok(Self(client::Client::connect(stream, &hello).await?))
    }

    /// What the daemon said during the handshake.
    pub fn welcome(&self) -> &Welcome {
        self.0.welcome()
    }

    /// Calls a control method and waits for its output.
    pub async fn call<M: Method<Service = Control>>(
        &self,
        method: M,
    ) -> Result<M::Output, ClientError> {
        Ok(self.0.call(method).await?)
    }

    /// Calls a streaming control method, like a session subscription. Dropping the stream
    /// cancels it on the daemon.
    pub async fn stream<M: Streaming<Service = Control>>(
        &self,
        method: M,
    ) -> Result<Subscription<M::Item>, ClientError> {
        Ok(self.0.stream(method).await?)
    }

    pub(crate) async fn connect_once(paths: &Paths) -> std::io::Result<Stream> {
        harness_platform::socket::connect(&paths.socket()).await
    }
}
