//! Client library for the hame daemon: connect (starting the daemon if needed), then make
//! typed control calls through the generic RPC client ([`client::Client::call`] and
//! [`client::Client::stream`]). [`Connection`] and [`SessionFeed`] carry on across a lost
//! connection.

mod auto_start;
mod feed;

use hame_proto::tunnel::{Git, Request, Service};
use std::ops::Deref;
use std::path::PathBuf;
use std::time::Duration;

use hame_platform::paths::Paths;
use hame_platform::socket::ConnectError;
use hame_proto::control::Control;
use hame_proto::rpc::client;
use hame_proto::rpc::handshake::Hello;
use interprocess::local_socket::tokio::Stream;

pub use auto_start::AutoStart;
pub use feed::{Connection, FeedItem, SessionFeed};
pub use hame_proto::rpc::client::Subscription;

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
    #[error("daemon: {0}")]
    Rpc(#[from] client::Error),
    #[error("{0}")]
    Tunnel(String),
}

/// How to connect.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub paths: Paths,
    /// What kind of client this is, e.g. "cli" or "tui". Shown in daemon logs.
    pub client_kind: String,
    /// Start the daemon if it isn't running. `None` fails with [`ClientError::NotRunning`].
    pub auto_start: Option<AutoStart>,
    /// Another of your nodes (its device key) to reach through this machine's daemon;
    /// `None` for this machine's.
    pub node: Option<String>,
}

impl ConnectOptions {
    pub fn new(paths: Paths, client_kind: impl Into<String>) -> Self {
        Self {
            paths,
            client_kind: client_kind.into(),
            auto_start: None,
            node: None,
        }
    }

    /// Connects to `node` through this machine's daemon instead.
    pub fn node(mut self, node: impl Into<String>) -> Self {
        self.node = Some(node.into());
        self
    }

    pub fn auto_start(mut self, auto_start: AutoStart) -> Self {
        self.auto_start = Some(auto_start);
        self
    }
}

/// A handshaken connection to the daemon; calls go through the generic RPC client.
#[derive(Debug)]
pub struct Client(client::Client<Control>);

impl Client {
    /// Connects to the daemon, starting it first if allowed and needed, or through it to
    /// the node `options` names.
    pub async fn connect(options: ConnectOptions) -> Result<Self, ClientError> {
        let hello = Hello::new::<Control>(&options.client_kind);
        let Some(node) = &options.node else {
            let stream = options.connect_local().await?;
            return Ok(Self(client::Client::connect(stream, &hello).await?));
        };

        let tunnel = options.tunnel(node, Service::Control).await?;

        Ok(Self(client::Client::connect(tunnel, &hello).await?))
    }
}

/// A stream speaking git's protocol with a git service for a project on `node`, through
/// the daemon's tunnel.
pub async fn git_stream(
    options: &ConnectOptions,
    node: &str,
    git: Git,
) -> Result<Stream, ClientError> {
    options.tunnel(node, Service::Git(git)).await
}

impl ConnectOptions {
    /// Connects to the daemon's socket, starting the daemon first if allowed and needed.
    async fn connect_local(&self) -> Result<Stream, ClientError> {
        match self.paths.socket().connect().await {
            Ok(stream) => Ok(stream),
            Err(ConnectError::Absent) => match &self.auto_start {
                Some(auto_start) => auto_start.start_and_connect(&self.paths).await,
                None => Err(ClientError::NotRunning),
            },
            Err(ConnectError::Io(e)) => Err(ClientError::Connect(e)),
        }
    }

    /// A pipe to `service` on `node` through the daemon's tunnel socket.
    async fn tunnel(&self, node: &str, to: Service) -> Result<Stream, ClientError> {
        let mut tunnel = self.connect_tunnel().await?;
        let request = Request {
            node: node.to_string(),
            to,
        };
        hame_proto::tunnel::request(&mut tunnel, &request)
            .await
            .map_err(ClientError::Connect)?
            .map_err(ClientError::Tunnel)?;

        Ok(tunnel)
    }

    /// Connects to the daemon's tunnel socket. The daemon binds it before its main socket,
    /// so once the main one connects, so does this.
    async fn connect_tunnel(&self) -> Result<Stream, ClientError> {
        let tunnel = self.paths.tunnel_socket();
        if let Err(ConnectError::Absent) = tunnel.connect().await.as_ref().map(|_| ()) {
            self.connect_local().await?;
        }

        tunnel.connect().await.map_err(|e| match e {
            ConnectError::Absent => ClientError::NotRunning,
            ConnectError::Io(e) => ClientError::Connect(e),
        })
    }
}

impl Deref for Client {
    type Target = client::Client<Control>;

    fn deref(&self) -> &client::Client<Control> {
        &self.0
    }
}
