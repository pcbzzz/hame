//! Client library for the harness daemon: connect (starting the daemon if needed),
//! handshake, and make typed calls.
//!
//! Requests are matched to responses by id through a background reader task, so many
//! calls can be in flight on one connection. Streams build on the same reader later.

mod spawn;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use harness_proto::frame::{self, FrameError};
use harness_proto::handshake::{Hello, HelloReply, Rejected, Welcome};
use harness_proto::message::{
    Call, ClientMessage, ErrorBody, Outcome, RequestId, ServerMessage, ShutdownResult,
    StatusResult, decode_result,
};
use harness_proto::paths::Paths;
use interprocess::local_socket::tokio::{Stream, prelude::*};
use serde::de::DeserializeOwned;
use tokio::io::WriteHalf;
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;
use tracing::debug;

pub use spawn::AutoStart;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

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

/// How to connect.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub paths: Paths,
    /// What kind of client this is, e.g. "cli" or "tui". Shown in daemon logs.
    pub client_kind: String,
    /// Start the daemon if it isn't running. `None` fails with [`ClientError::NotRunning`].
    pub auto_start: Option<AutoStart>,
    /// Protocol versions to offer. Defaults to everything this build supports.
    pub protocol_versions: Vec<u32>,
}

impl ConnectOptions {
    pub fn new(paths: Paths, client_kind: impl Into<String>) -> Self {
        Self {
            paths,
            client_kind: client_kind.into(),
            auto_start: None,
            protocol_versions: harness_proto::SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
        }
    }

    pub fn auto_start(mut self, auto_start: AutoStart) -> Self {
        self.auto_start = Some(auto_start);
        self
    }
}

type Pending = Arc<std::sync::Mutex<HashMap<RequestId, oneshot::Sender<Outcome>>>>;

/// A handshaken connection to the daemon.
#[derive(Debug)]
pub struct Client {
    writer: Mutex<WriteHalf<Stream>>,
    pending: Pending,
    next_id: AtomicU64,
    welcome: Welcome,
    reader: JoinHandle<()>,
}

impl Client {
    /// Connects to the daemon, starting it first if allowed and needed.
    pub async fn connect(options: ConnectOptions) -> Result<Self, ClientError> {
        let stream = match connect_once(&options.paths).await {
            Ok(stream) => stream,
            Err(e) if daemon_absent(&e) => match &options.auto_start {
                Some(auto_start) => auto_start.start_and_connect(&options.paths).await?,
                None => return Err(ClientError::NotRunning),
            },
            Err(e) => return Err(ClientError::Connect(e)),
        };
        Self::handshake(stream, &options).await
    }

    async fn handshake(stream: Stream, options: &ConnectOptions) -> Result<Self, ClientError> {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let mut hello = Hello::new(options.client_kind.clone());
        hello
            .protocol_versions
            .clone_from(&options.protocol_versions);
        frame::write(&mut writer, &hello).await?;
        let reply: HelloReply = tokio::time::timeout(HANDSHAKE_TIMEOUT, frame::read(&mut reader))
            .await
            .map_err(|_| ClientError::HandshakeTimedOut)??;
        let welcome = match reply {
            HelloReply::Welcome(welcome) => welcome,
            HelloReply::Rejected(rejected) => return Err(ClientError::Rejected(rejected)),
        };

        let pending: Pending = Arc::default();
        let reader = tokio::spawn(read_loop(reader, Arc::clone(&pending)));
        Ok(Self {
            writer: Mutex::new(writer),
            pending,
            next_id: AtomicU64::new(1),
            welcome,
            reader,
        })
    }

    /// What the daemon said during the handshake.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Sends a call and waits for its result.
    pub async fn call<T: DeserializeOwned>(&self, call: Call) -> Result<T, ClientError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .expect("pending map poisoned")
            .insert(id, tx);

        let sent = {
            let mut writer = self.writer.lock().await;
            frame::write(&mut *writer, &ClientMessage::Request(call.into_request(id))).await
        };
        if let Err(e) = sent {
            self.pending
                .lock()
                .expect("pending map poisoned")
                .remove(&id);
            return Err(e.into());
        }
        let outcome = rx.await.map_err(|_| ClientError::Disconnected)?;
        decode_result(outcome).map_err(ClientError::Daemon)
    }

    pub async fn status(&self) -> Result<StatusResult, ClientError> {
        self.call(Call::DaemonStatus).await
    }

    pub async fn shutdown(&self) -> Result<ShutdownResult, ClientError> {
        self.call(Call::DaemonShutdown).await
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// Delivers responses to waiting calls until the connection ends. When it ends, every
/// pending call's sender is dropped, so those calls fail with `Disconnected`.
async fn read_loop(mut reader: tokio::io::ReadHalf<Stream>, pending: Pending) {
    loop {
        match frame::read::<_, ServerMessage>(&mut reader).await {
            Ok(ServerMessage::Response(response)) => {
                let waiter = pending
                    .lock()
                    .expect("pending map poisoned")
                    .remove(&response.id);
                match waiter {
                    Some(tx) => {
                        let _ = tx.send(response.outcome);
                    }
                    None => debug!(id = response.id, "response for unknown request"),
                }
            }
            Ok(ServerMessage::Unknown) => debug!("ignoring message of unknown kind"),
            Err(e) => {
                debug!(error = %e, "connection to daemon ended");
                break;
            }
        }
    }
    pending.lock().expect("pending map poisoned").clear();
}

pub(crate) async fn connect_once(paths: &Paths) -> std::io::Result<Stream> {
    let name = harness_daemon_socket_name(paths)?;
    Stream::connect(name).await
}

/// Whether a connect error means "no daemon is listening" (as opposed to, say, permissions).
pub(crate) fn daemon_absent(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}

#[cfg(unix)]
fn harness_daemon_socket_name(
    paths: &Paths,
) -> std::io::Result<interprocess::local_socket::Name<'static>> {
    use interprocess::local_socket::GenericFilePath;
    paths
        .socket()
        .to_fs_name::<GenericFilePath>()
        .map(|n| n.into_owned())
}

#[cfg(windows)]
fn harness_daemon_socket_name(
    paths: &Paths,
) -> std::io::Result<interprocess::local_socket::Name<'static>> {
    use interprocess::local_socket::GenericNamespaced;
    paths
        .pipe_name()
        .to_ns_name::<GenericNamespaced>()
        .map(|n| n.into_owned())
}
