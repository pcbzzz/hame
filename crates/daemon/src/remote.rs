//! Remote clients over iroh (docs/architecture/networking.md): an endpoint keyed by the
//! device key, serving the control service to devices in the device list.

use std::sync::Arc;

use hame_identity::DeviceSecret;
use iroh::endpoint::{BindError, presets};
use iroh::{Endpoint, RelayMode};
use tracing::{info, warn};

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

    pub(crate) async fn bind(self, key: DeviceSecret) -> Result<Endpoint, BindError> {
        let builder = match self {
            Self::Public => Endpoint::builder(presets::N0),
            Self::Local => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        };

        builder
            .secret_key(key)
            .alpns(vec![CONTROL_ALPN.to_vec()])
            .bind()
            .await
    }
}

/// Accepts connections until the endpoint closes. A device not in the device list is
/// refused before any call.
pub(crate) async fn serve(endpoint: Endpoint, shared: Arc<Shared>) {
    while let Some(incoming) = endpoint.accept().await {
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let connection = match incoming.await {
                Ok(connection) => connection,
                Err(e) => return warn!("an iroh connection failed: {e}"),
            };
            let peer = connection.remote_id();
            if !shared.devices.contains(peer).await {
                info!(%peer, "refused a device not in the device list");
                return connection.close(1u32.into(), b"not one of this user's devices");
            }

            let Ok((send, recv)) = connection.accept_bi().await else {
                return;
            };
            connection::serve_remote(tokio::io::join(recv, send), shared).await;
        });
    }
}
