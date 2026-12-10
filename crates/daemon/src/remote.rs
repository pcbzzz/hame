//! Remote clients over iroh (docs/architecture/networking.md): an endpoint keyed by the
//! device key, serving the control service to devices in the device list.

use std::sync::Arc;

use hame_identity::{DeviceKey, DeviceSecret};
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::{BindError, Connection, presets};
use iroh::{Endpoint, RelayMode};
use tracing::{info, warn};

use crate::git::{self, GIT_ALPN};
use crate::gossip::GOSSIP_ALPN;
use crate::pairing::PAIR_ALPN;
use crate::sync::{self, SYNC_ALPN};
use crate::{Shared, connection};

/// The control service's ALPN; each service has its own (docs/architecture/protocol.md).
pub const CONTROL_ALPN: &[u8] = b"hame/control/1";

/// How the endpoint finds and is found by other devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    /// iroh's public relays and address lookup.
    Public,
    /// Direct addresses only; nothing leaves the machine. For tests.
    Local,
}

impl Network {
    /// The network `HAME_NETWORK` names: `public` or `local`.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "public" => Some(Self::Public),
            "local" => Some(Self::Local),
            _ => None,
        }
    }

    /// Binds the endpoint; `known` holds addresses learned from pairing, so your nodes
    /// reach each other on a network with no lookup.
    pub(crate) async fn bind(
        self,
        key: DeviceSecret,
        known: MemoryLookup,
    ) -> Result<Endpoint, BindError> {
        let builder = match self {
            Self::Public => Endpoint::builder(presets::N0),
            Self::Local => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        };

        builder
            .address_lookup(known)
            .secret_key(key)
            .alpns(vec![
                CONTROL_ALPN.to_vec(),
                PAIR_ALPN.to_vec(),
                SYNC_ALPN.to_vec(),
                GOSSIP_ALPN.to_vec(),
                GIT_ALPN.to_vec(),
            ])
            .bind()
            .await
    }
}

/// Accepts connections until the endpoint closes. Any device may ask to pair; one not in
/// the device list is refused the control service before any call.
pub(crate) async fn serve(shared: Arc<Shared>) {
    while let Some(incoming) = shared.endpoint.accept().await {
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let connection = match incoming.await {
                Ok(connection) => connection,
                Err(e) => return warn!("an iroh connection failed: {e}"),
            };
            let peer = connection.remote_id();
            if connection.alpn() == PAIR_ALPN {
                if let Ok((send, recv)) = connection.accept_bi().await {
                    shared.pairing.answer(peer, send, recv).await;
                }
                return;
            }
            if !shared.devices.contains(peer).await {
                info!(%peer, "refused a device not in the device list");
                return connection.close(1u32.into(), b"not one of this user's devices");
            }

            if connection.alpn() == GOSSIP_ALPN {
                if shared
                    .mesh
                    .gossip()
                    .handle_connection(connection.clone())
                    .await
                    .is_ok()
                {
                    revoked(&shared, peer).await;
                    cut_off(&connection, peer);
                }
                return;
            }

            let Ok((send, recv)) = connection.accept_bi().await else {
                return;
            };
            if connection.alpn() == SYNC_ALPN {
                return sync::answer(&shared, peer, send, recv).await;
            }
            if connection.alpn() == GIT_ALPN {
                return git::serve(&shared, peer, send, recv).await;
            }
            tokio::select! {
                () = connection::serve_remote(tokio::io::join(recv, send), Arc::clone(&shared), peer) => {}
                () = revoked(&shared, peer) => cut_off(&connection, peer),
            }
        });
    }
}

/// Resolves once `peer` is no longer in the device list, so a device revoked while
/// connected is cut off too.
async fn revoked(shared: &Shared, peer: DeviceKey) {
    let mut changes = shared.devices.changes();
    while changes.changed().await.is_ok() {
        if !shared.devices.contains(peer).await {
            return;
        }
    }
    std::future::pending().await
}

fn cut_off(connection: &Connection, peer: DeviceKey) {
    info!(%peer, "closed a revoked device's connection");
    connection.close(2u32.into(), b"this device was removed");
}
