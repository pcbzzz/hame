//! One client connection: check who it is, handshake, then serve requests concurrently.
//!
//! Tasks per connection:
//! - a reader task that turns frames into messages (reading frames inside `select!` isn't
//!   safe: a cancelled read could lose half a frame),
//! - one writer task, the only thing that writes to the socket,
//! - one task per request, so a long-lived stream doesn't block other calls.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use harness_proto::frame::{self, FrameError};
use harness_proto::handshake::{self, DaemonInfo, Hello, HelloReply};
use harness_proto::message::{
    Call, ClientMessage, ConfigResult, CredentialListResult, CredentialResult, Done, ErrorBody,
    ErrorCode, InputSendResult, ProjectListResult, ProjectResult, Request, RequestId, Response,
    ServerMessage, SessionListResult, SessionResult, ShutdownResult, StatusResult, StreamEnded,
    StreamItem, WorkspaceListResult, error_response, ok_response,
};
use harness_proto::session::{SessionEvent, SubscriptionItem};
use harness_store::{Item, StoreError};
use interprocess::local_socket::tokio::Stream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::Shared;

/// How long a client gets to send its hello before being disconnected.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Outgoing messages buffered per connection before request tasks wait for the socket.
const OUTGOING_BUFFER: usize = 256;

/// An outgoing message, with an optional notice once it has been written and flushed.
type Outgoing = (ServerMessage, Option<oneshot::Sender<()>>);

pub(crate) async fn serve(stream: Stream, shared: Arc<Shared>) {
    if !harness_platform::socket::peer_allowed(&stream, shared.owner_uid) {
        return;
    }
    let (mut reader, mut writer) = tokio::io::split(stream);

    let hello: Hello = match tokio::time::timeout(HELLO_TIMEOUT, frame::read(&mut reader)).await {
        Ok(Ok(hello)) => hello,
        Ok(Err(e)) => {
            debug!(error = %e, "connection closed before handshake");
            return;
        }
        Err(_) => {
            debug!("client sent no hello in time");
            return;
        }
    };
    let reply = handshake::negotiate(
        &hello,
        DaemonInfo {
            version: harness_proto::VERSION.to_string(),
            pid: std::process::id(),
        },
    );
    let protocol_version = match &reply {
        HelloReply::Welcome(w) => Some(w.protocol_version),
        HelloReply::Rejected(r) => {
            info!(client = %hello.client.kind, reason = ?r.reason, "rejected client: {}", r.message);
            None
        }
    };
    if let Err(e) = frame::write(&mut writer, &reply).await {
        debug!(error = %e, "could not send handshake reply");
        return;
    }
    let Some(protocol_version) = protocol_version else {
        return;
    };
    debug!(client = %hello.client.kind, version = %hello.client.version, protocol_version, "client connected");

    let (out_tx, mut out_rx) = mpsc::channel::<Outgoing>(OUTGOING_BUFFER);
    let writer_task = tokio::spawn(async move {
        while let Some((message, written)) = out_rx.recv().await {
            if let Err(e) = frame::write(&mut writer, &message).await {
                debug!(error = %e, "client went away");
                break;
            }
            if let Some(written) = written {
                let _ = written.send(());
            }
        }
    });

    let (in_tx, in_rx) = mpsc::channel::<ClientMessage>(64);
    let reader_task = tokio::spawn(async move {
        loop {
            match frame::read::<_, ClientMessage>(&mut reader).await {
                Ok(message) => {
                    if in_tx.send(message).await.is_err() {
                        break;
                    }
                }
                Err(FrameError::Closed) => break,
                Err(e) => {
                    warn!(error = %e, "dropping connection after unreadable frame");
                    break;
                }
            }
        }
    });

    let ctx = Arc::new(RequestContext {
        shared,
        protocol_version,
        out: out_tx,
        // This handler serves the local socket; remote transports will pass false.
        local: true,
    });
    serve_requests(ctx, in_rx).await;
    reader_task.abort();
    let _ = writer_task.await;
}

/// Runs requests until the client goes away, then stops the ones still running (dropping
/// their streams).
async fn serve_requests(ctx: Arc<RequestContext>, mut in_rx: mpsc::Receiver<ClientMessage>) {
    let mut running: HashMap<RequestId, oneshot::Sender<()>> = HashMap::new();
    let mut tasks: JoinSet<RequestId> = JoinSet::new();
    loop {
        tokio::select! {
            message = in_rx.recv() => match message {
                Some(ClientMessage::Request(request)) => {
                    let id = request.id;
                    if running.contains_key(&id) {
                        let error = ErrorBody::new(ErrorCode::InvalidParams, format!("request id {id} is already in use"));
                        let _ = ctx.out.send((ServerMessage::Response(error_response(id, error)), None)).await;
                        continue;
                    }
                    let (cancel_tx, cancel_rx) = oneshot::channel();
                    running.insert(id, cancel_tx);
                    let ctx = Arc::clone(&ctx);
                    tasks.spawn(async move {
                        if let Some(response) = handle(&ctx, request, cancel_rx).await {
                            let _ = ctx.out.send((ServerMessage::Response(response), None)).await;
                        }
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

struct RequestContext {
    shared: Arc<Shared>,
    protocol_version: u32,
    out: mpsc::Sender<Outgoing>,
    /// Whether the client connected through the local socket. Secrets may only be
    /// handled for local clients.
    local: bool,
}

/// Answers one request. Streams send their items through `ctx.out` before returning the
/// final response. Returns `None` when the response has already been sent.
async fn handle(
    ctx: &RequestContext,
    request: Request,
    cancel: oneshot::Receiver<()>,
) -> Option<Response> {
    let id = request.id;
    if *ctx.shared.shutdown.borrow() {
        return Some(error_response(
            id,
            ErrorBody::new(ErrorCode::ShuttingDown, "daemon is shutting down"),
        ));
    }
    let call = match Call::from_request(&request) {
        Ok(call) => call,
        Err(error) => return Some(error_response(id, error)),
    };
    let store = &ctx.shared.store;
    let result = match call {
        Call::DaemonStatus => {
            return Some(ok_response(
                id,
                &StatusResult {
                    daemon_version: harness_proto::VERSION.to_string(),
                    protocol_version: ctx.protocol_version,
                    pid: std::process::id(),
                    uptime_secs: ctx.shared.started.elapsed().as_secs(),
                },
            ));
        }
        Call::DaemonShutdown => {
            // Make sure the reply reaches the client before the daemon starts exiting.
            let (written_tx, written_rx) = oneshot::channel();
            let reply = ServerMessage::Response(ok_response(id, &ShutdownResult {}));
            if ctx.out.send((reply, Some(written_tx))).await.is_ok() {
                let _ = tokio::time::timeout(Duration::from_secs(2), written_rx).await;
            }
            let _ = ctx.shared.shutdown.send(true);
            return None;
        }
        Call::SessionCreate(params) => {
            // Sessions only run in projects you've added (D57).
            let working_dir = params.working_dir;
            let (location, canonical) = match ctx.shared.config.locate(&working_dir).await {
                Ok(found) => found,
                Err(error) => return Some(error_response(id, error)),
            };
            if location.project.is_none() {
                let candidate = location
                    .untrusted
                    .map(|p| p.display().to_string())
                    .unwrap_or(working_dir);
                return Some(error_response(
                    id,
                    ErrorBody::new(
                        ErrorCode::NotTrusted,
                        format!("{candidate} isn't a project you've added; add it to trust it"),
                    ),
                ));
            }
            store
                .create_session(params.title, Some(canonical.display().to_string()))
                .await
                .map(|w| to_result(&SessionResult { session: w.session }))
                .map_err(store_error)
        }
        Call::ConfigResolve(params) => ctx
            .shared
            .config
            .resolve(&params.path)
            .await
            .map(|(resolution, _)| to_result(&ConfigResult { resolution })),
        Call::ConfigSubscribe(params) => {
            return Some(subscribe_config(ctx, id, &params.path, cancel).await);
        }
        Call::ProjectAdd(params) => ctx
            .shared
            .config
            .add_project(&params.path)
            .await
            .map(|project| to_result(&ProjectResult { project })),
        Call::ProjectRemove(params) => ctx
            .shared
            .config
            .remove_project(&params.path)
            .await
            .map(|project| to_result(&ProjectResult { project })),
        Call::ProjectList => ctx
            .shared
            .config
            .list_projects()
            .await
            .map(|projects| to_result(&ProjectListResult { projects })),
        Call::WorkspaceAdd(params) => ctx
            .shared
            .config
            .add_workspace(&params.path)
            .await
            .map(|workspaces| to_result(&WorkspaceListResult { workspaces })),
        Call::WorkspaceRemove(params) => ctx
            .shared
            .config
            .remove_workspace(&params.path)
            .await
            .map(|workspaces| to_result(&WorkspaceListResult { workspaces })),
        Call::WorkspaceList => Ok(to_result(&WorkspaceListResult {
            workspaces: ctx.shared.config.list_workspaces(),
        })),
        Call::SessionList(params) => store
            .list_sessions(params.include_archived)
            .await
            .map(|sessions| to_result(&SessionListResult { sessions }))
            .map_err(store_error),
        Call::SessionRename(params) => store
            .append(
                params.session,
                SessionEvent::Renamed {
                    title: params.title,
                },
            )
            .await
            .map(|w| to_result(&SessionResult { session: w.session }))
            .map_err(store_error),
        Call::SessionArchive(params) => store
            .append(params.session, SessionEvent::Archived)
            .await
            .map(|w| to_result(&SessionResult { session: w.session }))
            .map_err(store_error),
        Call::SessionUnarchive(params) => store
            .append(params.session, SessionEvent::Unarchived)
            .await
            .map(|w| to_result(&SessionResult { session: w.session }))
            .map_err(store_error),
        Call::CredentialAdd(params) => {
            if !ctx.local {
                return Some(error_response(id, forbidden()));
            }
            ctx.shared
                .credentials
                .add(params)
                .await
                .map(|credential| to_result(&CredentialResult { credential }))
        }
        Call::CredentialList => ctx
            .shared
            .credentials
            .list()
            .await
            .map(|credentials| to_result(&CredentialListResult { credentials })),
        Call::CredentialRemove(params) => {
            if !ctx.local {
                return Some(error_response(id, forbidden()));
            }
            ctx.shared
                .credentials
                .remove(params.id)
                .await
                .map(|credential| to_result(&CredentialResult { credential }))
        }
        Call::CredentialSetDefault(params) => ctx
            .shared
            .credentials
            .set_default(params.id)
            .await
            .map(|credential| to_result(&CredentialResult { credential })),
        Call::SessionSubscribe(params) => {
            return Some(subscribe(ctx, id, params.session, params.after_seq, cancel).await);
        }
        Call::SessionInterrupt(params) => match store.session(params.session).await {
            Ok(Some(_)) => {
                ctx.shared.agents.interrupt(params.session);
                Ok(to_result(&Done {}))
            }
            Ok(None) => Err(store_error(StoreError::NotFound(params.session))),
            Err(e) => Err(store_error(e)),
        },
        Call::InputSend(params) => ctx
            .shared
            .agents
            .send(params.session, params.text, params.mode)
            .await
            .map(|id| to_result(&InputSendResult { id })),
        Call::InputEdit(params) => store
            .append(
                params.session,
                SessionEvent::InputEdited {
                    id: params.id,
                    text: params.text,
                },
            )
            .await
            .map(|_| to_result(&Done {}))
            .map_err(store_error),
        Call::InputSetMode(params) => store
            .append(
                params.session,
                SessionEvent::InputModeChanged {
                    id: params.id,
                    mode: params.mode,
                },
            )
            .await
            .map(|_| to_result(&Done {}))
            .map_err(store_error),
        Call::PermissionAnswer(params) => ctx
            .shared
            .agents
            .answer(params.session, params.id, params.answer)
            .map(|()| to_result(&Done {})),
        Call::InputCancel(params) => store
            .append(
                params.session,
                SessionEvent::InputCancelled { id: params.id },
            )
            .await
            .map(|_| to_result(&Done {}))
            .map_err(store_error),
    };
    Some(match result {
        Ok(outcome) => Response { id, outcome },
        Err(error) => error_response(id, error),
    })
}

/// Streams the settings for a folder: the current resolution, then a fresh one whenever
/// the config that applies there changes, until cancelled.
async fn subscribe_config(
    ctx: &RequestContext,
    id: RequestId,
    path: &str,
    mut cancel: oneshot::Receiver<()>,
) -> Response {
    let mut subscription = match ctx.shared.config.subscribe(path).await {
        Ok(subscription) => subscription,
        Err(error) => return error_response(id, error),
    };
    let mut next = Some(subscription.initial.clone());
    loop {
        let resolution = match next.take() {
            Some(resolution) => resolution,
            None => tokio::select! {
                _ = &mut cancel => {
                    return error_response(id, ErrorBody::new(ErrorCode::Cancelled, "subscription cancelled"));
                }
                update = subscription.updates.recv() => match update {
                    Some(resolution) => resolution,
                    None => return ok_response(id, &StreamEnded {}),
                },
            },
        };
        let item = match serde_json::to_value(&resolution) {
            Ok(item) => item,
            Err(e) => {
                return error_response(id, ErrorBody::new(ErrorCode::Internal, e.to_string()));
            }
        };
        if ctx
            .out
            .send((ServerMessage::StreamItem(StreamItem { id, item }), None))
            .await
            .is_err()
        {
            return ok_response(id, &StreamEnded {});
        }
    }
}

/// Streams a session: stored history, `CaughtUp`, a snapshot of any response still
/// streaming, then stored events and live output as they happen.
async fn subscribe(
    ctx: &RequestContext,
    id: RequestId,
    session: harness_proto::session::SessionId,
    after: harness_proto::session::Seq,
    mut cancel: oneshot::Receiver<()>,
) -> Response {
    // Live output first, so nothing streamed while history is read is missed.
    let live = ctx.shared.agents.live(session);
    let mut live_rx = live.subscribe();
    let mut subscription = match ctx.shared.store.subscribe(session, after).await {
        Ok(subscription) => subscription,
        Err(e) => return error_response(id, store_error(e)),
    };
    let mut caught_up = false;
    loop {
        let item = tokio::select! {
            _ = &mut cancel => {
                return error_response(id, ErrorBody::new(ErrorCode::Cancelled, "subscription cancelled"));
            }
            item = subscription.next() => match item {
                Ok(Some(Item::Event(record))) => SubscriptionItem::Event {
                    record: Box::new((*record).clone()),
                },
                Ok(Some(Item::CaughtUp(seq))) => {
                    caught_up = true;
                    if !send_item(ctx, id, &SubscriptionItem::CaughtUp { seq }).await {
                        return ok_response(id, &StreamEnded {});
                    }
                    match live.snapshot() {
                        Some(snapshot) => snapshot,
                        None => continue,
                    }
                }
                Ok(None) => return ok_response(id, &StreamEnded {}),
                Err(e) => return error_response(id, store_error(e)),
            },
            live_item = live_rx.recv(), if caught_up => match live_item {
                Ok(item) => item,
                // Fell behind: a fresh snapshot replaces the missed deltas.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => match live.snapshot() {
                    Some(snapshot) => snapshot,
                    None => continue,
                },
                Err(tokio::sync::broadcast::error::RecvError::Closed) => continue,
            },
        };
        if !send_item(ctx, id, &item).await {
            // The connection is closing; nobody is left to answer.
            return ok_response(id, &StreamEnded {});
        }
    }
}

/// Sends one stream item. False if the connection is closing.
async fn send_item(ctx: &RequestContext, id: RequestId, item: &SubscriptionItem) -> bool {
    let item = match serde_json::to_value(item) {
        Ok(item) => item,
        Err(e) => {
            warn!(error = %e, "can't encode a stream item");
            return true;
        }
    };
    ctx.out
        .send((ServerMessage::StreamItem(StreamItem { id, item }), None))
        .await
        .is_ok()
}

fn to_result<T: serde::Serialize>(value: &T) -> harness_proto::message::Outcome {
    match serde_json::to_value(value) {
        Ok(value) => harness_proto::message::Outcome::Result(value),
        Err(e) => harness_proto::message::Outcome::Error(ErrorBody::new(
            ErrorCode::Internal,
            e.to_string(),
        )),
    }
}

fn forbidden() -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Forbidden,
        "credentials can only be managed from this machine",
    )
}

fn store_error(e: StoreError) -> ErrorBody {
    match e {
        StoreError::NotFound(id) => {
            ErrorBody::new(ErrorCode::NotFound, format!("session {id} not found"))
        }
        StoreError::InvalidEvent(message) => ErrorBody::new(ErrorCode::InvalidParams, message),
        StoreError::InputNotWaiting(id) => ErrorBody::new(
            ErrorCode::InvalidParams,
            format!("message {id} is no longer waiting"),
        ),
        other => {
            warn!(error = %other, "store error");
            ErrorBody::new(ErrorCode::Internal, other.to_string())
        }
    }
}
