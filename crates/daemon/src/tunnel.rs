//! The tunnel socket: pipes a local client's connection to another of your nodes over
//! iroh, as this node (docs/architecture/clients.md#across-machines).

use std::sync::Arc;

use hame_identity::DeviceKey;
use hame_platform::socket::PeerCheck;
use hame_proto::tunnel;
use interprocess::local_socket::tokio::Stream;
use tracing::debug;

use crate::Shared;
use crate::remote::CONTROL_ALPN;

/// Serves one client of the tunnel socket, once it's this daemon's own user.
pub(crate) async fn serve(mut stream: Stream, shared: Arc<Shared>) {
    if !stream.peer_is_own_user() {
        return;
    }
    let Ok(node) = tunnel::read_request(&mut stream).await else {
        return;
    };

    let (connection, mut remote) = match open(&node, &shared).await {
        Ok(opened) => opened,
        Err(reason) => {
            let _ = tunnel::reply(&mut stream, Some(&reason)).await;
            return;
        }
    };
    if tunnel::reply(&mut stream, None).await.is_err() {
        return;
    }
    if let Err(e) = tokio::io::copy_bidirectional(&mut stream, &mut remote).await {
        debug!("a tunnel to {node} ended: {e}");
    }
    connection.close(0u32.into(), b"done");
}

/// A connection to `node`, if it's another of your nodes and reachable, and a stream to its
/// control service.
async fn open(
    node: &str,
    shared: &Shared,
) -> Result<
    (
        iroh::endpoint::Connection,
        impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    ),
    String,
> {
    let key: DeviceKey = node
        .parse()
        .map_err(|_| format!("{node} isn't a device key"))?;
    if key == shared.endpoint.id() {
        return Err("that's this machine".into());
    }
    if !shared.devices.contains(key).await {
        return Err("that device isn't in your network".into());
    }

    let connection = shared
        .endpoint
        .connect(key, CONTROL_ALPN)
        .await
        .map_err(|e| format!("reaching the node: {e}"))?;
    let (send, recv) = connection.open_bi().await.map_err(|e| e.to_string())?;

    Ok((connection, tokio::io::join(recv, send)))
}
