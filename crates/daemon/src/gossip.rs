//! Spreading device list changes at once (docs/architecture/networking.md#the-gossip-mesh-shared-state):
//! your nodes share an iroh-gossip topic named after your user id, open only to listed
//! devices, and every change signed here is broadcast on it.

use std::sync::Arc;

use futures_util::StreamExt;
use hame_identity::Signed;
use iroh::Endpoint;
use iroh_gossip::{Event, Gossip, GossipSender, TopicId};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::Shared;

pub use iroh_gossip::ALPN as GOSSIP_ALPN;

#[derive(Debug)]
pub(crate) struct Mesh {
    gossip: Gossip,
    /// Set once this node is subscribed, which needs a network.
    topic: Mutex<Option<GossipSender>>,
}

impl Mesh {
    pub(crate) fn new(endpoint: Endpoint) -> Self {
        Self {
            gossip: Gossip::builder().spawn(endpoint),
            topic: Mutex::default(),
        }
    }

    pub(crate) fn gossip(&self) -> &Gossip {
        &self.gossip
    }

    /// Subscribes to the network's topic if not yet, and asks to join every other node.
    pub(crate) async fn join(&self, shared: &Arc<Shared>) {
        let Some(user) = shared.devices.user().await else {
            return;
        };
        let nodes = shared.devices.nodes().await;
        let mut topic = self.topic.lock().await;

        if let Some(sender) = topic.as_ref() {
            if let Err(e) = sender.join_peers(nodes).await {
                warn!("joining your nodes' gossip: {e}");
            }
            return;
        }
        let id = TopicId::from_bytes(blake3::derive_key("hame gossip topic v1", user.as_bytes()));
        let (sender, mut receiver) = match self.gossip.subscribe(id, nodes).await {
            Ok(subscribed) => subscribed.split(),
            Err(e) => return warn!("subscribing to your nodes' gossip: {e}"),
        };
        *topic = Some(sender);

        let shared = Arc::clone(shared);
        tokio::spawn(async move {
            while let Some(event) = receiver.next().await {
                match event {
                    Ok(Event::Received(message)) => {
                        let from = message.delivered_from;
                        let Ok(op) = Signed::from_bytes(&message.content) else {
                            continue;
                        };
                        match shared.devices.merge(vec![op]).await {
                            Ok(0) => {}
                            Ok(_) => info!(%from, "learned a device list change"),
                            // Most likely its parents haven't reached here yet.
                            Err(_) => crate::sync::spawn_with(Arc::clone(&shared), from),
                        }
                    }
                    Ok(event) => debug!("gossip: {event:?}"),
                    Err(e) => return warn!("your nodes' gossip stopped: {e}"),
                }
            }
        });
    }

    /// Sends a change signed here to every node in the topic.
    pub(crate) async fn broadcast(&self, op: &Signed) {
        let topic = self.topic.lock().await;
        let Some(sender) = topic.as_ref() else {
            return;
        };
        if let Err(e) = sender.broadcast(op.to_bytes().into()).await {
            warn!("broadcasting a device list change: {e}");
        }
    }
}
