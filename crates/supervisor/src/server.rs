//! Serving the daemon: one connection at a time in practice, any number in principle.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use harness_proto::frame::{FrameError, FrameReader, FrameWriter};
use harness_proto::supervisor::{Hello, HelloReply, Message, Request, SUPERVISOR_PROTOCOL_VERSION};
use interprocess::local_socket::tokio::Stream;
use tokio::sync::mpsc;
use tracing::debug;

use crate::process::Registry;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// Counts connected clients for the idle check; decrements when dropped.
pub(crate) struct ConnectionGuard(Arc<AtomicUsize>);

impl ConnectionGuard {
    pub(crate) fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) async fn serve(
    stream: Stream,
    registry: Arc<Registry>,
    owner_uid: Option<u32>,
    guard: ConnectionGuard,
) {
    let _guard = guard;
    if !harness_platform::socket::peer_allowed(&stream, owner_uid) {
        return;
    }
    let (reader, writer) = tokio::io::split(stream);
    let (mut reader, mut writer) = (FrameReader::new(reader), FrameWriter::new(writer));
    let hello: Hello = match tokio::time::timeout(HELLO_TIMEOUT, reader.read()).await {
        Ok(Ok(hello)) => hello,
        _ => return,
    };
    let reply = if hello.protocol_version == SUPERVISOR_PROTOCOL_VERSION {
        HelloReply::Welcome {
            protocol_version: SUPERVISOR_PROTOCOL_VERSION,
            supervisor_version: harness_proto::VERSION.to_string(),
            pid: std::process::id(),
        }
    } else {
        HelloReply::Rejected {
            message: format!(
                "client speaks supervisor protocol {}, this supervisor speaks {SUPERVISOR_PROTOCOL_VERSION}",
                hello.protocol_version
            ),
            protocol_version: SUPERVISOR_PROTOCOL_VERSION,
        }
    };
    let welcomed = matches!(reply, HelloReply::Welcome { .. });
    if writer.write(&reply).await.is_err() || !welcomed {
        return;
    }

    let (out, mut out_rx) = mpsc::channel::<Message>(256);
    let writer_task = tokio::spawn(async move {
        while let Some(message) = out_rx.recv().await {
            if writer.write(&message).await.is_err() {
                break;
            }
        }
    });
    let mut exits = registry.subscribe();
    let exit_out = out.clone();
    let exit_task = tokio::spawn(async move {
        loop {
            match exits.recv().await {
                Ok(info) => {
                    if exit_out.send(Message::Exited { info }).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    // The client can re-list to catch up; exits are also on disk.
                    debug!(skipped, "client fell behind on exit events");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    serve_requests(&mut reader, &registry, out).await;
    exit_task.abort();
    let _ = writer_task.await;
}

/// Answers requests until the client goes away.
async fn serve_requests(
    reader: &mut FrameReader<tokio::io::ReadHalf<Stream>>,
    registry: &Arc<Registry>,
    out: mpsc::Sender<Message>,
) {
    loop {
        let request: Request = match reader.read().await {
            Ok(request) => request,
            Err(FrameError::Closed) => break,
            Err(e) => {
                debug!(error = %e, "dropping supervisor connection after unreadable frame");
                break;
            }
        };
        let reply = match request {
            Request::Spawn { req, spec } => match registry.spawn(spec).await {
                Ok(info) => Message::Spawned { req, info },
                Err(error) => Message::Failed { req, error },
            },
            Request::List { req } => Message::Processes {
                req,
                processes: registry.list(),
            },
            Request::Signal { req, id, signal } => match registry.signal(&id, signal) {
                Ok(()) => Message::Done { req },
                Err(error) => Message::Failed { req, error },
            },
            Request::Forget { req, id } => match registry.forget(&id) {
                Ok(()) => Message::Done { req },
                Err(error) => Message::Failed { req, error },
            },
        };
        if out.send(reply).await.is_err() {
            break;
        }
    }
}
