//! Catching up on the device list and the session directory with your other nodes
//! (docs/architecture/networking.md#the-gossip-mesh-shared-state), for what gossip didn't
//! bring: on start, every few minutes, and when a gossiped change arrives before its
//! parents, each node swaps operation ids with another and sends what the other lacks.

use std::sync::Arc;
use std::time::Duration;

use hame_identity::{Back, DeviceKey, Have, Missing};
use iroh::endpoint::{RecvStream, SendStream};
use tracing::{debug, info};

use crate::Shared;
use crate::wire::{read, write};

/// The device list sync's ALPN.
pub const SYNC_ALPN: &[u8] = b"hame/sync/1";

/// How often every node is caught up with, for those offline when a change spread.
const INTERVAL: Duration = Duration::from_secs(5 * 60);

/// How long one exchange may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Joins your nodes' gossip and catches up with every node, now and then every
/// [`INTERVAL`], until the daemon stops.
pub(crate) async fn run(shared: Arc<Shared>) {
    loop {
        shared.mesh.join(&shared).await;
        crate::directory::Directory::tick(&shared).await;
        all(&shared).await;
        tokio::time::sleep(INTERVAL).await;
    }
}

/// Catches up with every other node at once.
async fn all(shared: &Arc<Shared>) {
    let nodes = shared.devices.nodes().await;
    let syncs = nodes.into_iter().map(|node| logged(shared, node));

    futures_util::future::join_all(syncs).await;
}

/// Catches up with `node` in the background.
pub(crate) fn spawn_with(shared: Arc<Shared>, node: DeviceKey) {
    tokio::spawn(async move { logged(&shared, node).await });
}

async fn logged(shared: &Shared, node: DeviceKey) {
    match tokio::time::timeout(TIMEOUT, with(shared, node)).await {
        Ok(Ok(0)) => {}
        Ok(Ok(new)) => info!(%node, new, "learned device list changes"),
        Ok(Err(e)) => debug!(%node, "couldn't catch up: {e}"),
        Err(_) => debug!(%node, "catching up timed out"),
    }
}

/// Catches up with `node`; returns how many operations were new here.
async fn with(shared: &Shared, node: DeviceKey) -> anyhow::Result<usize> {
    let connection = shared.endpoint.connect(node, SYNC_ALPN).await?;
    let (mut send, mut recv) = connection.open_bi().await?;

    let have = Have {
        ids: shared.devices.ids().await,
        snapshots: shared.directory.numbers().await,
        addrs: own_addrs(shared),
    };
    write(&mut send, &have).await?;
    let missing: Missing = read(&mut recv).await?;
    shared.addresses.learn(node, &missing.addrs).await;
    let new = shared
        .devices
        .merge(missing.ops)
        .await
        .map_err(|e| anyhow::anyhow!(e.message))?;
    for snapshot in missing.snapshots {
        shared.directory.accept(snapshot).await;
    }
    let back = Back {
        ops: shared.devices.ops(|id| missing.want.contains(id)).await?,
        snapshots: shared.directory.newer(&missing.numbers).await,
    };
    write(&mut send, &back).await?;
    send.finish()?;
    let _ = send.stopped().await;
    // Closed here, or it idles open and the endpoint waits on it when the daemon stops.
    connection.close(0u32.into(), b"done");

    Ok(new)
}

/// Answers a node catching up with this one.
pub(crate) async fn answer(
    shared: &Shared,
    peer: DeviceKey,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let answered = async {
        let have: Have = read(&mut recv).await?;
        shared.addresses.learn(peer, &have.addrs).await;
        let ours = shared.devices.ids().await;
        let missing = Missing {
            ops: shared.devices.ops(|id| !have.ids.contains(id)).await?,
            want: have.ids.difference(&ours).copied().collect(),
            snapshots: shared.directory.newer(&have.snapshots).await,
            numbers: shared.directory.numbers().await,
            addrs: own_addrs(shared),
        };
        write(&mut send, &missing).await?;

        let back: Back = read(&mut recv).await?;
        let new = shared
            .devices
            .merge(back.ops)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        for snapshot in back.snapshots {
            shared.directory.accept(snapshot).await;
        }
        anyhow::Ok(new)
    };

    match tokio::time::timeout(TIMEOUT, answered).await {
        Ok(Ok(0)) => {}
        Ok(Ok(new)) => info!(node = %peer, new, "learned device list changes"),
        Ok(Err(e)) => debug!(node = %peer, "a node couldn't catch up: {e}"),
        Err(_) => debug!(node = %peer, "a node catching up timed out"),
    }
}

fn own_addrs(shared: &Shared) -> Vec<std::net::SocketAddr> {
    shared.endpoint.addr().ip_addrs().copied().collect()
}
