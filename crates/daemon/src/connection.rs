//! One client connection: check who it is, handshake, then answer requests.

use std::sync::Arc;
use std::time::Duration;

use harness_proto::frame::{self, FrameError};
use harness_proto::handshake::{self, DaemonInfo, Hello, HelloReply};
use harness_proto::message::{
    Call, ClientMessage, ErrorBody, ErrorCode, Request, Response, ServerMessage, ShutdownResult,
    StatusResult, error_response, ok_response,
};
use interprocess::local_socket::tokio::{Stream, prelude::*};
use tracing::{debug, info, warn};

use crate::Shared;

/// How long a client gets to send its hello before being disconnected.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn serve(stream: Stream, shared: Arc<Shared>) {
    if !peer_allowed(&stream, &shared) {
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

    loop {
        let message: ClientMessage = match frame::read(&mut reader).await {
            Ok(message) => message,
            Err(FrameError::Closed) => break,
            Err(e) => {
                warn!(error = %e, "dropping connection after unreadable frame");
                break;
            }
        };
        let ClientMessage::Request(request) = message;
        let (response, then_shutdown) = handle(&request, protocol_version, &shared);
        if let Err(e) = frame::write(&mut writer, &ServerMessage::Response(response)).await {
            debug!(error = %e, "client went away");
            break;
        }
        if then_shutdown {
            let _ = shared.shutdown.send(true);
        }
    }
}

/// Answers one request. The bool says whether to shut down after the reply is sent.
fn handle(request: &Request, protocol_version: u32, shared: &Shared) -> (Response, bool) {
    if *shared.shutdown.borrow() {
        return (
            error_response(
                request.id,
                ErrorBody::new(ErrorCode::ShuttingDown, "daemon is shutting down"),
            ),
            false,
        );
    }
    match Call::from_request(request) {
        Ok(Call::DaemonStatus) => {
            let status = StatusResult {
                daemon_version: harness_proto::VERSION.to_string(),
                protocol_version,
                pid: std::process::id(),
                uptime_secs: shared.started.elapsed().as_secs(),
            };
            (ok_response(request.id, &status), false)
        }
        Ok(Call::DaemonShutdown) => (ok_response(request.id, &ShutdownResult {}), true),
        Err(error) => (error_response(request.id, error), false),
    }
}

/// Only the daemon's own OS user may connect. The socket's folder and file permissions
/// already enforce this; checking the peer's uid is a second layer.
fn peer_allowed(stream: &Stream, shared: &Shared) -> bool {
    let Some(owner) = shared.owner_uid else {
        return true;
    };
    match stream.peer_creds() {
        Ok(creds) => match creds.euid() {
            Some(uid) if uid == owner => true,
            Some(uid) => {
                warn!(uid, "refused connection from another user");
                false
            }
            None => true,
        },
        Err(e) => {
            warn!(error = %e, "could not read peer credentials; refusing connection");
            false
        }
    }
}
