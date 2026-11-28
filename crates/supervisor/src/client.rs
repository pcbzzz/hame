//! The daemon's side of the supervisor connection.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use harness_platform::paths::Paths;
use harness_platform::socket;
use harness_proto::frame::{FrameError, FrameReader, FrameWriter};
use harness_proto::supervisor::{
    Hello, HelloReply, Message, ProcessId, ProcessInfo, Req, Request, SUPERVISOR_PROTOCOL_VERSION,
    SpawnSpec, StopSignal,
};
use interprocess::local_socket::tokio::Stream;
use tokio::io::WriteHalf;
use tokio::sync::{Mutex, broadcast, oneshot};
use tokio::task::JoinHandle;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the supervisor is not running")]
    NotRunning,
    #[error("could not start the supervisor: {0}")]
    StartFailed(std::io::Error),
    #[error("the supervisor did not come up in time (see {0})")]
    StartTimedOut(String),
    #[error("could not connect to the supervisor: {0}")]
    Connect(std::io::Error),
    #[error("the supervisor refused the connection: {0}")]
    Rejected(String),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("{0}")]
    Failed(String),
    #[error("lost the connection to the supervisor")]
    Disconnected,
    #[error("unexpected reply from the supervisor")]
    Unexpected,
}

type Pending = Arc<std::sync::Mutex<HashMap<Req, oneshot::Sender<Message>>>>;

#[derive(Debug)]
pub struct SupervisorClient {
    writer: Mutex<FrameWriter<WriteHalf<Stream>>>,
    pending: Pending,
    next: AtomicU64,
    exits: broadcast::Sender<ProcessInfo>,
    reader: JoinHandle<()>,
    /// The supervisor's pid, from the handshake.
    pub supervisor_pid: u32,
}

impl SupervisorClient {
    /// Connects to a running supervisor.
    pub async fn connect(paths: &Paths) -> Result<Self, ClientError> {
        match socket::connect(&paths.supervisor_socket()).await {
            Ok(stream) => Self::handshake(stream).await,
            Err(e) if socket::is_absent(&e) => Err(ClientError::NotRunning),
            Err(e) => Err(ClientError::Connect(e)),
        }
    }

    /// Connects, starting `program supervisor` detached first if none is running.
    pub async fn connect_or_start(paths: &Paths, program: &Path) -> Result<Self, ClientError> {
        match Self::connect(paths).await {
            Err(ClientError::NotRunning) => {}
            other => return other,
        }
        harness_platform::spawn::spawn_detached(
            program,
            ["supervisor"],
            paths,
            &paths.supervisor_log(),
        )
        .map_err(ClientError::StartFailed)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut delay = Duration::from_millis(10);
        loop {
            match Self::connect(paths).await {
                Err(ClientError::NotRunning) if Instant::now() < deadline => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_millis(200));
                }
                Err(ClientError::NotRunning) => {
                    return Err(ClientError::StartTimedOut(
                        paths.supervisor_log().display().to_string(),
                    ));
                }
                other => return other,
            }
        }
    }

    async fn handshake(stream: Stream) -> Result<Self, ClientError> {
        let (reader, writer) = tokio::io::split(stream);
        let (mut reader, mut writer) = (FrameReader::new(reader), FrameWriter::new(writer));
        writer
            .write(&Hello {
                protocol_version: SUPERVISOR_PROTOCOL_VERSION,
                client_version: harness_proto::VERSION.to_string(),
            })
            .await?;
        let reply: HelloReply = tokio::time::timeout(Duration::from_secs(5), reader.read())
            .await
            .map_err(|_| ClientError::Disconnected)??;
        let supervisor_pid = match reply {
            HelloReply::Welcome { pid, .. } => pid,
            HelloReply::Rejected { message, .. } => return Err(ClientError::Rejected(message)),
        };
        let pending: Pending = Arc::default();
        let (exits, _) = broadcast::channel(256);
        let reader = tokio::spawn(read_loop(reader, Arc::clone(&pending), exits.clone()));
        Ok(Self {
            writer: Mutex::new(writer),
            pending,
            next: AtomicU64::new(1),
            exits,
            reader,
            supervisor_pid,
        })
    }

    /// Exit events for every command, from now on.
    pub fn exits(&self) -> broadcast::Receiver<ProcessInfo> {
        self.exits.subscribe()
    }

    async fn request(&self, make: impl FnOnce(Req) -> Request) -> Result<Message, ClientError> {
        let req = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .expect("pending poisoned")
            .insert(req, tx);
        let sent = {
            let mut writer = self.writer.lock().await;
            writer.write(&make(req)).await
        };
        if let Err(e) = sent {
            self.pending.lock().expect("pending poisoned").remove(&req);
            return Err(e.into());
        }
        match rx.await.map_err(|_| ClientError::Disconnected)? {
            Message::Failed { error, .. } => Err(ClientError::Failed(error)),
            message => Ok(message),
        }
    }

    pub async fn spawn(&self, spec: SpawnSpec) -> Result<ProcessInfo, ClientError> {
        match self.request(|req| Request::Spawn { req, spec }).await? {
            Message::Spawned { info, .. } => Ok(info),
            _ => Err(ClientError::Unexpected),
        }
    }

    pub async fn list(&self) -> Result<Vec<ProcessInfo>, ClientError> {
        match self.request(|req| Request::List { req }).await? {
            Message::Processes { processes, .. } => Ok(processes),
            _ => Err(ClientError::Unexpected),
        }
    }

    pub async fn signal(
        &self,
        id: impl Into<ProcessId>,
        signal: StopSignal,
    ) -> Result<(), ClientError> {
        let id = id.into();
        match self
            .request(|req| Request::Signal { req, id, signal })
            .await?
        {
            Message::Done { .. } => Ok(()),
            _ => Err(ClientError::Unexpected),
        }
    }

    pub async fn forget(&self, id: impl Into<ProcessId>) -> Result<(), ClientError> {
        let id = id.into();
        match self.request(|req| Request::Forget { req, id }).await? {
            Message::Done { .. } => Ok(()),
            _ => Err(ClientError::Unexpected),
        }
    }
}

impl Drop for SupervisorClient {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

async fn read_loop(
    mut reader: FrameReader<tokio::io::ReadHalf<Stream>>,
    pending: Pending,
    exits: broadcast::Sender<ProcessInfo>,
) {
    loop {
        match reader.read::<Message>().await {
            Ok(Message::Exited { info }) => {
                let _ = exits.send(info);
            }
            Ok(Message::Unknown) => {}
            Ok(message) => {
                let waiter = message
                    .req()
                    .and_then(|req| pending.lock().expect("pending poisoned").remove(&req));
                if let Some(tx) = waiter {
                    let _ = tx.send(message);
                }
            }
            Err(_) => break,
        }
    }
    pending.lock().expect("pending poisoned").clear();
}
