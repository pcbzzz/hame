//! Client library for the harness daemon: connect (starting the daemon if needed),
//! handshake, and make typed calls.
//!
//! Requests are matched to responses by id through a background reader task, so many
//! calls and streams can share one connection.

mod spawn;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use harness_proto::credential::{CredentialId, CredentialInfo, Secret};
use harness_proto::frame::{self, FrameError};
use harness_proto::handshake::{Hello, HelloReply, Rejected, Welcome};
use harness_proto::message::{
    Call, ClientMessage, CredentialAddParams, CredentialListResult, CredentialRef,
    CredentialResult, ErrorBody, Outcome, RequestId, ServerMessage, SessionCreateParams,
    SessionListParams, SessionListResult, SessionRef, SessionRenameParams, SessionResult,
    SessionSubscribeParams, ShutdownResult, StatusResult, decode_result,
};
use harness_proto::paths::Paths;
use harness_proto::session::{Seq, SessionId, SessionInfo, SubscriptionItem};
use interprocess::local_socket::tokio::{Stream, prelude::*};
use serde::de::DeserializeOwned;
use tokio::io::WriteHalf;
use tokio::sync::{Mutex, mpsc, oneshot};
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

/// What's waiting for messages with a given request id.
#[derive(Debug)]
enum Waiter {
    Call(oneshot::Sender<Outcome>),
    Stream(mpsc::Sender<StreamEvent>),
}

#[derive(Debug)]
enum StreamEvent {
    Item(serde_json::Value),
    End(Outcome),
}

type Pending = Arc<std::sync::Mutex<HashMap<RequestId, Waiter>>>;
type SharedWriter = Arc<Mutex<WriteHalf<Stream>>>;

/// Items buffered per stream before the connection's reader waits for the consumer.
const STREAM_BUFFER: usize = 256;

/// A handshaken connection to the daemon.
#[derive(Debug)]
pub struct Client {
    writer: SharedWriter,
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
            writer: Arc::new(Mutex::new(writer)),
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

    /// Registers a waiter for a new request id and sends the request.
    async fn send(&self, call: Call, waiter: Waiter) -> Result<RequestId, ClientError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        lock(&self.pending).insert(id, waiter);
        let sent = {
            let mut writer = self.writer.lock().await;
            frame::write(&mut *writer, &ClientMessage::Request(call.into_request(id))).await
        };
        if let Err(e) = sent {
            lock(&self.pending).remove(&id);
            return Err(e.into());
        }
        Ok(id)
    }

    /// Sends a call and waits for its result.
    pub async fn call<T: DeserializeOwned>(&self, call: Call) -> Result<T, ClientError> {
        let (tx, rx) = oneshot::channel();
        self.send(call, Waiter::Call(tx)).await?;
        let outcome = rx.await.map_err(|_| ClientError::Disconnected)?;
        decode_result(outcome).map_err(ClientError::Daemon)
    }

    pub async fn status(&self) -> Result<StatusResult, ClientError> {
        self.call(Call::DaemonStatus).await
    }

    pub async fn shutdown(&self) -> Result<ShutdownResult, ClientError> {
        self.call(Call::DaemonShutdown).await
    }

    pub async fn create_session(
        &self,
        title: Option<String>,
        working_dir: Option<String>,
    ) -> Result<SessionInfo, ClientError> {
        let result: SessionResult = self
            .call(Call::SessionCreate(SessionCreateParams {
                title,
                working_dir,
            }))
            .await?;
        Ok(result.session)
    }

    /// Sessions, newest first.
    pub async fn list_sessions(
        &self,
        include_archived: bool,
    ) -> Result<Vec<SessionInfo>, ClientError> {
        let result: SessionListResult = self
            .call(Call::SessionList(SessionListParams { include_archived }))
            .await?;
        Ok(result.sessions)
    }

    pub async fn rename_session(
        &self,
        session: SessionId,
        title: Option<String>,
    ) -> Result<SessionInfo, ClientError> {
        let result: SessionResult = self
            .call(Call::SessionRename(SessionRenameParams { session, title }))
            .await?;
        Ok(result.session)
    }

    pub async fn archive_session(&self, session: SessionId) -> Result<SessionInfo, ClientError> {
        let result: SessionResult = self
            .call(Call::SessionArchive(SessionRef { session }))
            .await?;
        Ok(result.session)
    }

    pub async fn unarchive_session(&self, session: SessionId) -> Result<SessionInfo, ClientError> {
        let result: SessionResult = self
            .call(Call::SessionUnarchive(SessionRef { session }))
            .await?;
        Ok(result.session)
    }

    /// Stores a provider credential in the daemon. With `verify`, the daemon checks it
    /// with the provider first.
    pub async fn add_credential(
        &self,
        provider: impl Into<String>,
        label: Option<String>,
        secret: Secret,
        verify: bool,
    ) -> Result<CredentialInfo, ClientError> {
        let result: CredentialResult = self
            .call(Call::CredentialAdd(CredentialAddParams {
                provider: provider.into(),
                label,
                secret,
                verify,
            }))
            .await?;
        Ok(result.credential)
    }

    pub async fn list_credentials(&self) -> Result<Vec<CredentialInfo>, ClientError> {
        let result: CredentialListResult = self.call(Call::CredentialList).await?;
        Ok(result.credentials)
    }

    pub async fn remove_credential(&self, id: CredentialId) -> Result<CredentialInfo, ClientError> {
        let result: CredentialResult = self
            .call(Call::CredentialRemove(CredentialRef { id }))
            .await?;
        Ok(result.credential)
    }

    pub async fn set_default_credential(
        &self,
        id: CredentialId,
    ) -> Result<CredentialInfo, ClientError> {
        let result: CredentialResult = self
            .call(Call::CredentialSetDefault(CredentialRef { id }))
            .await?;
        Ok(result.credential)
    }

    /// Subscribes to a session's events after `after_seq` (0 for everything): stored
    /// history, then `CaughtUp`, then live events. Dropping the subscription cancels it.
    pub async fn subscribe(
        &self,
        session: SessionId,
        after_seq: Seq,
    ) -> Result<Subscription, ClientError> {
        let (tx, rx) = mpsc::channel(STREAM_BUFFER);
        let call = Call::SessionSubscribe(SessionSubscribeParams { session, after_seq });
        let id = self.send(call, Waiter::Stream(tx)).await?;
        Ok(Subscription {
            id,
            rx,
            writer: Arc::clone(&self.writer),
            pending: Arc::clone(&self.pending),
            finished: false,
        })
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// A live stream of a session's events. Ends when the daemon ends it, the connection is
/// lost, or it's dropped (which cancels it on the daemon).
#[derive(Debug)]
pub struct Subscription {
    id: RequestId,
    rx: mpsc::Receiver<StreamEvent>,
    writer: SharedWriter,
    pending: Pending,
    finished: bool,
}

impl Subscription {
    /// The next item, `Some(Err(..))` if the stream failed, or `None` once it has ended.
    pub async fn next(&mut self) -> Option<Result<SubscriptionItem, ClientError>> {
        if self.finished {
            return None;
        }
        match self.rx.recv().await {
            Some(StreamEvent::Item(value)) => Some(serde_json::from_value(value).map_err(|e| {
                ClientError::Daemon(ErrorBody::new(
                    harness_proto::message::ErrorCode::Internal,
                    format!("could not decode stream item: {e}"),
                ))
            })),
            Some(StreamEvent::End(outcome)) => {
                self.finished = true;
                match outcome {
                    Outcome::Result(_) => None,
                    Outcome::Error(error) => Some(Err(ClientError::Daemon(error))),
                }
            }
            None => {
                self.finished = true;
                Some(Err(ClientError::Disconnected))
            }
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        lock(&self.pending).remove(&self.id);
        let writer = Arc::clone(&self.writer);
        let id = self.id;
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let mut writer = writer.lock().await;
                let _ = frame::write(&mut *writer, &ClientMessage::Cancel { id }).await;
            });
        }
    }
}

fn lock(pending: &Pending) -> std::sync::MutexGuard<'_, HashMap<RequestId, Waiter>> {
    pending.lock().expect("pending map poisoned")
}

/// Delivers responses and stream items until the connection ends. When it ends, every
/// waiter is dropped, so pending calls fail with `Disconnected` and streams end.
async fn read_loop(mut reader: tokio::io::ReadHalf<Stream>, pending: Pending) {
    loop {
        match frame::read::<_, ServerMessage>(&mut reader).await {
            Ok(ServerMessage::Response(response)) => {
                let waiter = lock(&pending).remove(&response.id);
                match waiter {
                    Some(Waiter::Call(tx)) => {
                        let _ = tx.send(response.outcome);
                    }
                    Some(Waiter::Stream(tx)) => {
                        let _ = tx.send(StreamEvent::End(response.outcome)).await;
                    }
                    None => debug!(
                        id = response.id,
                        "response for unknown or cancelled request"
                    ),
                }
            }
            Ok(ServerMessage::StreamItem(item)) => {
                // Clone the sender out so the lock isn't held while waiting on the consumer.
                let tx = match lock(&pending).get(&item.id) {
                    Some(Waiter::Stream(tx)) => Some(tx.clone()),
                    _ => None,
                };
                match tx {
                    Some(tx) => {
                        let _ = tx.send(StreamEvent::Item(item.item)).await;
                    }
                    None => debug!(id = item.id, "stream item for unknown or cancelled request"),
                }
            }
            Ok(ServerMessage::Unknown) => debug!("ignoring message of unknown kind"),
            Err(e) => {
                debug!(error = %e, "connection to daemon ended");
                break;
            }
        }
    }
    lock(&pending).clear();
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
