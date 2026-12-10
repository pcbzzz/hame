//! The tunnel socket: pipes a local client's connection to a service on another of your
//! nodes over iroh, as this node (docs/architecture/clients.md#across-machines).

use std::sync::Arc;

use hame_identity::DeviceKey;
use hame_platform::socket::PeerCheck;
use hame_proto::tunnel::{self, Request, Service};
use interprocess::local_socket::tokio::Stream;
use iroh::endpoint::Connection;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tracing::debug;

use crate::Shared;
use crate::git::GIT_ALPN;
use crate::remote::CONTROL_ALPN;

/// Serves one client of the tunnel socket, once it's this daemon's own user.
pub(crate) async fn serve(mut stream: Stream, shared: Arc<Shared>) {
    if !stream.peer_is_own_user() {
        return;
    }
    let Ok(request) = tunnel::read_request::<_, Request>(&mut stream).await else {
        return;
    };

    let (connection, remote) = match open(&request, &shared).await {
        Ok(opened) => opened,
        Err(reason) => {
            let _ = tunnel::reply(&mut stream, Some(&reason)).await;
            return;
        }
    };
    if tunnel::reply(&mut stream, None).await.is_err() {
        return;
    }
    if let Err(e) = pipe(stream, remote).await {
        debug!("a tunnel to {} ended: {e}", request.node);
    }
    connection.close(0u32.into(), b"done");
}

/// Pipes `client` and `server` both ways until the server's side ends, then closes both.
/// A client such as git keeps its side open until it sees the end, so waiting for both
/// sides to end would never finish.
pub(crate) async fn pipe(
    client: impl AsyncRead + AsyncWrite,
    server: impl AsyncRead + AsyncWrite,
) -> std::io::Result<()> {
    let (mut from_client, mut to_client) = tokio::io::split(client);
    let (mut from_server, mut to_server) = tokio::io::split(server);
    let up = async {
        tokio::io::copy(&mut from_client, &mut to_server).await?;
        to_server.shutdown().await?;
        std::future::pending().await
    };
    let down = async {
        tokio::io::copy(&mut from_server, &mut to_client).await?;
        to_client.shutdown().await
    };

    tokio::select! {
        done = down => done,
        failed = up => failed,
    }
}

/// A connection to the node, if it's another of your nodes and reachable, and a stream to
/// the service asked for.
async fn open(
    request: &Request,
    shared: &Shared,
) -> Result<(Connection, impl AsyncRead + AsyncWrite + Unpin), String> {
    let node = &request.node;
    let key: DeviceKey = node
        .parse()
        .map_err(|_| format!("{node} isn't a device key"))?;
    if key == shared.endpoint.id() {
        return Err("that's this machine".into());
    }
    if !shared.devices.contains(key).await {
        return Err("that device isn't in your network".into());
    }

    let alpn = match request.to {
        Service::Control => CONTROL_ALPN,
        Service::Git(_) => GIT_ALPN,
    };
    let connection = shared
        .endpoint
        .connect(key, alpn)
        .await
        .map_err(|e| format!("reaching the node: {e}"))?;
    let (send, recv) = connection.open_bi().await.map_err(|e| e.to_string())?;
    let mut stream = tokio::io::join(recv, send);
    if let Service::Git(git) = &request.to {
        tunnel::request(&mut stream, git)
            .await
            .map_err(|e| e.to_string())??;
    }

    Ok((connection, stream))
}
