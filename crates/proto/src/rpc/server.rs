//! The serving side of a connection: handshake, then each request in its own task, answered
//! through its method's types.
//!
//! Tasks per connection:
//! - a reader task that turns frames into messages (reading frames inside `select!` isn't
//!   safe: a cancelled read could lose half a frame),
//! - one writer task, the only thing that writes to the stream,
//! - one task per request, so a long-lived stream doesn't block other calls.

use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::rpc::frame::{FrameError, FrameReader, FrameWriter};
use crate::rpc::handshake::{Hello, HelloReply};
use crate::rpc::message::{
    ClientMessage, ErrorBody, ErrorCode, Request, RequestId, Response, ServerMessage, StreamItem,
};
use crate::rpc::{Method, Service, Streaming};

/// How long a caller gets to send its hello before being disconnected.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Outgoing messages buffered per connection before request tasks wait for the stream.
const OUTGOING_BUFFER: usize = 256;

/// An outgoing message, with a notice once it has been written and flushed.
type Outgoing = (ServerMessage, oneshot::Sender<()>);

/// Answers the requests of one service. One handler can serve many connections.
pub trait Handler: Send + Sync + Sized + 'static {
    type Service: Service;

    /// Answers one request, usually by matching its method name and running it.
    fn handle(&self, request: Incoming) -> impl Future<Output = ()> + Send;

    /// Serves one connection until the caller goes away: handshake, then requests
    /// concurrently. Requests still running when it ends are stopped.
    fn serve<T>(self: Arc<Self>, stream: T) -> impl Future<Output = ()> + Send
    where
        T: AsyncRead + AsyncWrite + Send + 'static,
    {
        async move {
            let (reader, writer) = tokio::io::split(stream);
            let (mut reader, mut writer) = (FrameReader::new(reader), FrameWriter::new(writer));
            let Some(protocol_version) =
                accept::<Self::Service, _, _>(&mut reader, &mut writer).await
            else {
                return;
            };

            let (out, out_rx) = mpsc::channel::<Outgoing>(OUTGOING_BUFFER);
            let (in_tx, in_rx) = mpsc::channel::<ClientMessage>(64);
            let writer_task = tokio::spawn(write_all(writer, out_rx));
            let reader_task = tokio::spawn(read_all(reader, in_tx));
            Connection {
                handler: self,
                protocol_version,
                out,
            }
            .run(in_rx)
            .await;

            reader_task.abort();
            let _ = writer_task.await;
        }
    }
}

/// The handshake: reads the caller's hello and answers it. The agreed protocol version, or
/// `None` if the caller is gone or was rejected.
async fn accept<S, R, W>(reader: &mut FrameReader<R>, writer: &mut FrameWriter<W>) -> Option<u32>
where
    S: Service,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let hello: Hello = match tokio::time::timeout(HELLO_TIMEOUT, reader.read()).await {
        Ok(Ok(hello)) => hello,
        Ok(Err(e)) => {
            debug!(error = %e, "connection closed before its hello");
            return None;
        }
        Err(_) => {
            debug!("caller sent no hello in time");
            return None;
        }
    };
    let reply = hello.negotiate::<S>();
    if let Err(e) = writer.write(&reply).await {
        debug!(error = %e, "could not send the handshake reply");
        return None;
    }

    match reply {
        HelloReply::Welcome(welcome) => {
            debug!(caller = %hello.client.kind, version = %hello.client.version, protocol_version = welcome.protocol_version, "connected");
            Some(welcome.protocol_version)
        }
        HelloReply::Rejected(rejected) => {
            info!(caller = %hello.client.kind, "rejected: {}", rejected.message);
            None
        }
    }
}

/// Writes outgoing messages until the connection closes; the only writer to the stream.
async fn write_all<W: AsyncWrite + Unpin>(
    mut writer: FrameWriter<W>,
    mut out_rx: mpsc::Receiver<Outgoing>,
) {
    while let Some((message, written)) = out_rx.recv().await {
        if let Err(e) = writer.write(&message).await {
            debug!(error = %e, "caller went away");
            break;
        }
        let _ = written.send(());
    }
}

/// Reads the caller's messages until it goes away. Reads happen here rather than in a
/// `select!`, where a cancelled read could lose half a frame.
async fn read_all<R: AsyncRead + Unpin>(
    mut reader: FrameReader<R>,
    in_tx: mpsc::Sender<ClientMessage>,
) {
    loop {
        match reader.read::<ClientMessage>().await {
            Ok(message) => {
                if in_tx.send(message).await.is_err() {
                    break;
                }
            }
            Err(FrameError::Closed) => break,
            Err(e) => {
                warn!(error = %e, "dropping the connection after an unreadable frame");
                break;
            }
        }
    }
}

/// One connection's requests while it lasts.
struct Connection<H> {
    handler: Arc<H>,
    protocol_version: u32,
    out: mpsc::Sender<Outgoing>,
}

impl<H: Handler> Connection<H> {
    /// Runs requests until the caller goes away, then stops the ones still running.
    async fn run(self, mut in_rx: mpsc::Receiver<ClientMessage>) {
        let mut running: HashMap<RequestId, oneshot::Sender<()>> = HashMap::new();
        let mut tasks: JoinSet<RequestId> = JoinSet::new();
        loop {
            tokio::select! {
                message = in_rx.recv() => match message {
                    Some(ClientMessage::Request(request)) => {
                        let id = request.id;
                        let (cancel_tx, cancel) = oneshot::channel();
                        let incoming = Incoming {
                            request,
                            protocol_version: self.protocol_version,
                            out: self.out.clone(),
                            cancel,
                        };
                        if running.contains_key(&id) {
                            let error = ErrorBody::new(
                                ErrorCode::InvalidParams,
                                format!("request id {id} is already in use"),
                            );
                            incoming.fail(error).await;
                            continue;
                        }
                        running.insert(id, cancel_tx);
                        let handler = Arc::clone(&self.handler);
                        tasks.spawn(async move {
                            handler.handle(incoming).await;
                            id
                        });
                    }
                    Some(ClientMessage::Cancel { id }) => {
                        if let Some(cancel) = running.remove(&id) {
                            let _ = cancel.send(());
                        }
                    }
                    None => break,
                },
                Some(done) = tasks.join_next() => {
                    if let Ok(id) = done {
                        running.remove(&id);
                    }
                }
            }
        }

        tasks.shutdown().await;
    }
}

/// One request, to be answered exactly once through its method's types.
#[derive(Debug)]
pub struct Incoming {
    request: Request,
    protocol_version: u32,
    out: mpsc::Sender<Outgoing>,
    cancel: oneshot::Receiver<()>,
}

impl Incoming {
    /// The method called, to dispatch on.
    pub fn method(&self) -> &str {
        &self.request.method
    }

    /// The protocol version agreed in the handshake.
    pub fn protocol_version(&self) -> u32 {
        self.protocol_version
    }

    /// Runs method `M`: decodes its params, runs `run`, and answers with its output or
    /// error. Returns once the answer is written to the connection.
    pub async fn run<M, F, Fut>(self, run: F)
    where
        M: Method,
        F: FnOnce(M) -> Fut,
        Fut: Future<Output = Result<M::Output, ErrorBody>>,
    {
        let result = match self.request.params::<M>() {
            Ok(params) => run(params).await,
            Err(error) => Err(error),
        };

        Self::answer(&self.out, self.request.id, result).await;
    }

    /// Runs streaming method `M`: like [`Incoming::run`], with an [`Items`] to send its items
    /// through first.
    pub async fn run_stream<M, F, Fut>(self, run: F)
    where
        M: Streaming,
        F: FnOnce(M, Items<M::Item>) -> Fut,
        Fut: Future<Output = Result<M::Output, ErrorBody>>,
    {
        let id = self.request.id;
        let items = Items {
            id,
            out: self.out.clone(),
            cancel: self.cancel,
            item: PhantomData,
        };
        let result = match self.request.params::<M>() {
            Ok(params) => run(params, items).await,
            Err(error) => Err(error),
        };

        Self::answer(&self.out, id, result).await;
    }

    /// Answers with an error without running anything, like for a method this server
    /// doesn't know.
    pub async fn fail(self, error: ErrorBody) {
        Self::answer::<()>(&self.out, self.request.id, Err(error)).await;
    }

    /// Answers that the method isn't one this service has.
    pub async fn unknown(self) {
        let error = ErrorBody::new(
            ErrorCode::UnknownMethod,
            format!("unknown method `{}`", self.request.method),
        );

        self.fail(error).await;
    }

    async fn answer<T: Serialize>(
        out: &mpsc::Sender<Outgoing>,
        id: RequestId,
        result: Result<T, ErrorBody>,
    ) {
        let (written_tx, written) = oneshot::channel();
        let response = ServerMessage::Response(Response::new(id, result));
        if out.send((response, written_tx)).await.is_ok() {
            let _ = written.await;
        }
    }
}

/// Where a streaming method sends its items.
#[derive(Debug)]
pub struct Items<T> {
    id: RequestId,
    out: mpsc::Sender<Outgoing>,
    cancel: oneshot::Receiver<()>,
    item: PhantomData<fn(T)>,
}

impl<T: Serialize> Items<T> {
    /// Sends one item. False once the connection is closing, when nobody is left to read.
    pub async fn send(&self, item: &T) -> bool {
        let item = serde_json::to_value(item).expect("stream items serialize to JSON");
        let (written, _) = oneshot::channel();

        self.out
            .send((
                ServerMessage::StreamItem(StreamItem { id: self.id, item }),
                written,
            ))
            .await
            .is_ok()
    }

    /// Resolves when the caller cancels the stream, with the error to end it with.
    pub async fn cancelled(&mut self) -> ErrorBody {
        let _ = (&mut self.cancel).await;

        ErrorBody::new(ErrorCode::Cancelled, "cancelled")
    }
}
