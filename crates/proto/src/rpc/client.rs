//! The calling side of a connection to a service: handshake, then typed calls and streams.
//!
//! Requests are matched to responses by id through a background reader task, so many calls
//! and streams can share one connection.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, MutexGuard};
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::debug;

use crate::rpc::frame::{FrameError, FrameReader, FrameWriter};
use crate::rpc::handshake::{Hello, HelloReply, Rejected, Welcome};
use crate::rpc::message::{
    ClientMessage, ErrorBody, ErrorCode, Outcome, Request, RequestId, ServerMessage,
};
use crate::rpc::{Method, Service, Streaming};

/// How long a server gets to answer the hello.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Items buffered per stream before the connection's reader waits for the consumer.
const STREAM_BUFFER: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the server refused the connection: {}", .0.message)]
    Rejected(Rejected),
    #[error("the server did not answer the handshake in time")]
    HandshakeTimedOut,
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the server returned an error: {0}")]
    Remote(ErrorBody),
    #[error("lost the connection")]
    Disconnected,
}

type Writer = Arc<Mutex<FrameWriter<Box<dyn AsyncWrite + Unpin + Send>>>>;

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

/// The requests still waiting for an answer, by id.
#[derive(Debug, Default)]
struct Pending(std::sync::Mutex<HashMap<RequestId, Waiter>>);

impl Pending {
    fn lock(&self) -> MutexGuard<'_, HashMap<RequestId, Waiter>> {
        self.0.lock().expect("pending map poisoned")
    }
}

/// A handshaken connection to a server of service `S`.
pub struct Client<S> {
    writer: Writer,
    pending: Arc<Pending>,
    next_id: AtomicU64,
    welcome: Welcome,
    reader: JoinHandle<()>,
    service: PhantomData<fn() -> S>,
}

impl<S: Service> Client<S> {
    /// Sends `hello` over `stream`, and on a welcome starts reading answers.
    pub async fn connect<T>(stream: T, hello: &Hello) -> Result<Self, Error>
    where
        T: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (reader, writer) = tokio::io::split(stream);
        let writer: Box<dyn AsyncWrite + Unpin + Send> = Box::new(writer);
        let (mut reader, mut writer) = (FrameReader::new(reader), FrameWriter::new(writer));

        writer.write(hello).await?;
        let reply: HelloReply = tokio::time::timeout(HANDSHAKE_TIMEOUT, reader.read())
            .await
            .map_err(|_| Error::HandshakeTimedOut)??;
        let welcome = match reply {
            HelloReply::Welcome(welcome) => welcome,
            HelloReply::Rejected(rejected) => return Err(Error::Rejected(rejected)),
        };

        let pending = Arc::new(Pending::default());
        let reader = tokio::spawn(Self::read_loop(reader, Arc::clone(&pending)));

        Ok(Self {
            writer: Arc::new(Mutex::new(writer)),
            pending,
            next_id: AtomicU64::new(1),
            welcome,
            reader,
            service: PhantomData,
        })
    }

    /// What the server said during the handshake.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Whether the connection has ended; every later call fails with `Disconnected`.
    pub fn is_closed(&self) -> bool {
        self.reader.is_finished()
    }

    /// Calls a method and waits for its output.
    pub async fn call<M: Method<Service = S>>(&self, method: M) -> Result<M::Output, Error> {
        let (tx, rx) = oneshot::channel();
        self.send(&method, Waiter::Call(tx)).await?;
        let outcome = rx.await.map_err(|_| Error::Disconnected)?;

        outcome.decode().map_err(Error::Remote)
    }

    /// Calls a streaming method. Dropping the stream cancels it on the server.
    pub async fn stream<M: Streaming<Service = S>>(
        &self,
        method: M,
    ) -> Result<Subscription<M::Item>, Error> {
        let (tx, rx) = mpsc::channel(STREAM_BUFFER);
        let id = self.send(&method, Waiter::Stream(tx)).await?;

        Ok(Subscription {
            id,
            rx,
            writer: Arc::clone(&self.writer),
            pending: Arc::clone(&self.pending),
            finished: false,
            item: PhantomData,
        })
    }

    /// Registers a waiter for a new request id and sends the request.
    async fn send<M: Method>(&self, method: &M, waiter: Waiter) -> Result<RequestId, Error> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.pending.lock().insert(id, waiter);
        let message = ClientMessage::Request(Request::new(id, method));

        let sent = self.writer.lock().await.write(&message).await;
        if let Err(e) = sent {
            self.pending.lock().remove(&id);
            return Err(e.into());
        }

        Ok(id)
    }

    /// Delivers responses and stream items until the connection ends. When it ends, every
    /// waiter is dropped, so pending calls fail with `Disconnected` and streams end.
    async fn read_loop<R: AsyncRead + Unpin>(mut reader: FrameReader<R>, pending: Arc<Pending>) {
        loop {
            match reader.read::<ServerMessage>().await {
                Ok(ServerMessage::Response(response)) => {
                    let waiter = pending.lock().remove(&response.id);
                    match waiter {
                        Some(Waiter::Call(tx)) => {
                            let _ = tx.send(response.outcome);
                        }
                        Some(Waiter::Stream(tx)) => {
                            let _ = tx.send(StreamEvent::End(response.outcome)).await;
                        }
                        None => debug!(id = response.id, "response for an unknown request"),
                    }
                }
                Ok(ServerMessage::StreamItem(item)) => {
                    // Clone the sender out so the lock isn't held while waiting on the consumer.
                    let tx = match pending.lock().get(&item.id) {
                        Some(Waiter::Stream(tx)) => Some(tx.clone()),
                        _ => None,
                    };
                    match tx {
                        Some(tx) => {
                            let _ = tx.send(StreamEvent::Item(item.item)).await;
                        }
                        None => debug!(id = item.id, "stream item for an unknown request"),
                    }
                }
                Ok(ServerMessage::Unknown) => debug!("ignoring a message of unknown kind"),
                Err(e) => {
                    debug!(error = %e, "connection ended");
                    break;
                }
            }
        }

        pending.lock().clear();
    }
}

impl<S> std::fmt::Debug for Client<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("welcome", &self.welcome)
            .finish_non_exhaustive()
    }
}

impl<S> Drop for Client<S> {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// A live stream of items. Ends when the server ends it, the connection is lost, or it's
/// dropped (which cancels it on the server).
pub struct Subscription<T> {
    id: RequestId,
    rx: mpsc::Receiver<StreamEvent>,
    writer: Writer,
    pending: Arc<Pending>,
    finished: bool,
    item: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> Subscription<T> {
    /// The next item, `Some(Err(..))` if the stream failed, or `None` once it has ended.
    pub async fn next(&mut self) -> Option<Result<T, Error>> {
        if self.finished {
            return None;
        }

        match self.rx.recv().await {
            Some(StreamEvent::Item(value)) => Some(serde_json::from_value(value).map_err(|e| {
                Error::Remote(ErrorBody::new(
                    ErrorCode::Internal,
                    format!("could not decode a stream item: {e}"),
                ))
            })),
            Some(StreamEvent::End(outcome)) => {
                self.finished = true;
                match outcome {
                    Outcome::Result(_) => None,
                    Outcome::Error(error) => Some(Err(Error::Remote(error))),
                }
            }
            None => {
                self.finished = true;
                Some(Err(Error::Disconnected))
            }
        }
    }
}

impl<T> std::fmt::Debug for Subscription<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("id", &self.id)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl<T> Drop for Subscription<T> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.pending.lock().remove(&self.id);
        let writer = Arc::clone(&self.writer);
        let id = self.id;
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = writer
                    .lock()
                    .await
                    .write(&ClientMessage::Cancel { id })
                    .await;
            });
        }
    }
}
