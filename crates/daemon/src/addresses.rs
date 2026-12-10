//! Where your other nodes were last reached: kept in the store and handed to the endpoint
//! as an address lookup, so they're found on a network with no lookup service, even after
//! a restart.

use std::net::SocketAddr;
use std::sync::Arc;

use hame_identity::DeviceKey;
use hame_store::{Store, StoreError};
use iroh::address_lookup::MemoryLookup;
use iroh::{EndpointAddr, TransportAddr};
use tracing::warn;

#[derive(Debug, Clone)]
pub(crate) struct Addresses {
    store: Arc<Store>,
    lookup: MemoryLookup,
}

impl Addresses {
    /// The addresses stored by earlier runs.
    pub(crate) async fn load(store: Arc<Store>) -> Result<Self, StoreError> {
        let lookup = MemoryLookup::new();
        for (key, addrs) in store.read(|r| r.node_addresses().all()).await? {
            let key: [u8; 32] = key.try_into().expect("stored keys are 32 bytes");
            let key = DeviceKey::from_bytes(&key).expect("stored keys are device keys");
            lookup.add_endpoint_info(address(key, &parse(&addrs)));
        }

        Ok(Self { store, lookup })
    }

    /// The lookup the endpoint finds your nodes in.
    pub(crate) fn lookup(&self) -> MemoryLookup {
        self.lookup.clone()
    }

    /// Records where `key` can be reached now.
    pub(crate) async fn learn(&self, key: DeviceKey, addrs: &[SocketAddr]) {
        self.lookup.add_endpoint_info(address(key, addrs));
        let text = addrs
            .iter()
            .map(SocketAddr::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let stored = self
            .store
            .write(move |w| w.node_addresses().set(key.as_bytes(), &text))
            .await;
        if let Err(e) = stored {
            warn!("storing {key}'s addresses: {e}");
        }
    }
}

fn parse(addrs: &str) -> Vec<SocketAddr> {
    addrs.split(',').filter_map(|a| a.parse().ok()).collect()
}

fn address(key: DeviceKey, addrs: &[SocketAddr]) -> EndpointAddr {
    EndpointAddr::from_parts(key, addrs.iter().copied().map(TransportAddr::Ip))
}
