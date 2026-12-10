//! Spreading device list changes at once (docs/architecture/networking.md#the-gossip-mesh-shared-state):
//! your nodes share an iroh-gossip topic named after your user id, open only to listed
//! devices, which carries every device list change signed here and this node's snapshot
//! for the session directory.

use std::sync::Arc;

use futures_util::StreamExt;
use hame_identity::{Signed, Snapshot};
use iroh::Endpoint;
use iroh_gossip::{Event, Gossip, GossipSender, TopicId};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::Shared;

pub use iroh_gossip::ALPN as GOSSIP_ALPN;

/// The largest gossip message: a snapshot of [`crate::directory`]'s most sessions.
const MAX_MESSAGE: usize = 256 << 10;

/// What travels on the topic, as postcard.
#[derive(Debug, Serialize, Deserialize)]
enum Message {
    Change(Signed),
    Snapshot(Snapshot),
}

#[derive(Debug)]
pub(crate) struct Mesh {
    gossip: Gossip,
    /// Set once this node is subscribed, which needs a network.
    topic: Mutex<Option<GossipSender>>,
}

impl Mesh {
    pub(crate) fn new(endpoint: Endpoint) -> Self {
        Self {
            gossip: Gossip::builder()
                .max_message_size(MAX_MESSAGE)
                .spawn(endpoint),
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
                        match postcard::from_bytes(&message.content) {
                            Ok(Message::Change(op)) => match shared.devices.merge(vec![op]).await {
                                Ok(0) => {}
                                Ok(_) => info!(%from, "learned a device list change"),
                                // Most likely its parents haven't reached here yet.
                                Err(_) => crate::sync::spawn_with(Arc::clone(&shared), from),
                            },
                            Ok(Message::Snapshot(snapshot)) => {
                                shared.directory.accept(snapshot).await;
                            }
                            Err(_) => debug!(%from, "an unreadable gossip message"),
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
        self.send(Message::Change(op.clone())).await;
    }

    /// Sends this node's snapshot to every node in the topic.
    pub(crate) async fn broadcast_snapshot(&self, snapshot: &Snapshot) {
        self.send(Message::Snapshot(snapshot.clone())).await;
    }

    async fn send(&self, message: Message) {
        let topic = self.topic.lock().await;
        let Some(sender) = topic.as_ref() else {
            return;
        };
        let bytes = postcard::to_stdvec(&message).expect("gossip messages serialize");
        if let Err(e) = sender.broadcast(bytes.into()).await {
            warn!("broadcasting on your nodes' gossip: {e}");
        }
    }
}
