//! The session directory (docs/architecture/networking.md#the-session-directory-and-presence):
//! this node's signed snapshot of itself, published on gossip when it changes and at least
//! once a minute, and the newest snapshot from each of your other nodes.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hame_identity::{DeviceKey, DeviceSecret, Snapshot};
use hame_proto::control::directory::{Directory as Listing, DirectoryNode, NodeInfo};
use hame_proto::rpc::message::ErrorBody;
use hame_store::{Store, StoreError};
use tokio::sync::Mutex;
use tracing::warn;

use crate::Shared;
use crate::config::ConfigService;
use crate::devices::DeviceService;

/// How often this node checks whether its sessions or projects changed: a read of two
/// small tables, and a broadcast only when they did.
const CHECK: Duration = Duration::from_secs(2);

/// The longest between two snapshots from a node: its heartbeat.
const HEARTBEAT: Duration = Duration::from_secs(60);

/// How old a node's newest snapshot may be while it counts as online: three heartbeats.
const ONLINE: Duration = Duration::from_secs(3 * 60);

/// The most sessions a snapshot lists, newest first, so it fits one gossip message.
const MAX_SESSIONS: usize = 200;

#[derive(Debug)]
pub(crate) struct Directory {
    store: Arc<Store>,
    key: DeviceSecret,
    devices: Arc<DeviceService>,
    config: Arc<ConfigService>,

    /// This node's last published snapshot and what it said.
    own: Mutex<Option<(NodeInfo, Snapshot)>>,
    /// The newest snapshot from each other node.
    held: Mutex<BTreeMap<DeviceKey, Snapshot>>,
}

impl Directory {
    /// The snapshots stored by earlier runs.
    pub(crate) async fn load(
        store: Arc<Store>,
        key: DeviceSecret,
        devices: Arc<DeviceService>,
        config: Arc<ConfigService>,
    ) -> Result<Self, StoreError> {
        let held = store
            .read(|r| r.node_snapshots().all())
            .await?
            .iter()
            .map(|bytes| Snapshot::from_bytes(bytes).expect("stored snapshots were checked"))
            .map(|snapshot| (snapshot.node, snapshot))
            .collect();

        Ok(Self {
            store,
            key,
            devices,
            config,
            own: Mutex::default(),
            held: Mutex::new(held),
        })
    }

    /// Publishes this node's snapshot whenever it changes, and at least every
    /// [`HEARTBEAT`], until the daemon stops.
    pub(crate) async fn run(shared: Arc<Shared>) {
        let mut interval = tokio::time::interval(CHECK);
        loop {
            interval.tick().await;
            Self::tick(&shared).await;
        }
    }

    /// Publishes this node's snapshot if it changed or is a heartbeat old.
    pub(crate) async fn tick(shared: &Shared) {
        if shared.devices.user().await.is_none() {
            return;
        }
        match shared.directory.publish().await {
            Ok(Some(snapshot)) => shared.mesh.broadcast_snapshot(&snapshot).await,
            Ok(None) => {}
            Err(e) => warn!("building this node's snapshot: {}", e.message),
        }
    }

    /// Signs a new snapshot if this node's info changed or the last is a heartbeat old.
    async fn publish(&self) -> Result<Option<Snapshot>, ErrorBody> {
        let info = self.info().await?;
        let mut own = self.own.lock().await;
        let last = own.as_ref().map(|(info, snapshot)| (info, snapshot.number));
        let now = now_ms();
        if let Some((said, number)) = last
            && *said == info
            && now.saturating_sub(number) < HEARTBEAT.as_millis() as u64
        {
            return Ok(None);
        }

        let number = last.map_or(now, |(_, number)| now.max(number + 1));
        let body = serde_json::to_vec(&info).expect("node info serializes");
        let snapshot = Snapshot::sign(&self.key, number, body);
        *own = Some((info, snapshot.clone()));

        Ok(Some(snapshot))
    }

    /// What this node says about itself now.
    async fn info(&self) -> Result<NodeInfo, ErrorBody> {
        let projects = self.config.list_projects().await?;
        let mut sessions = self.store.read(|r| r.sessions().list(false)).await?;
        sessions.sort_by_key(|s| std::cmp::Reverse(s.created_at));
        sessions.truncate(MAX_SESSIONS);
        // Moves with every event; left out so a running turn doesn't republish each time.
        for session in &mut sessions {
            session.last_seq = Default::default();
        }

        Ok(NodeInfo {
            name: hame_platform::machine::name(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            projects,
            sessions,
        })
    }

    /// Keeps a snapshot from another node if it's signed by a listed node and newer than
    /// the one held; returns whether it was kept.
    pub(crate) async fn accept(&self, snapshot: Snapshot) -> bool {
        let node = snapshot.node;
        if node == self.key.public() || !snapshot.verifies() || !self.devices.contains(node).await {
            return false;
        }
        let mut held = self.held.lock().await;
        if held.get(&node).is_some_and(|h| h.number >= snapshot.number) {
            return false;
        }

        let bytes = snapshot.to_bytes();
        let stored = self
            .store
            .write(move |w| w.node_snapshots().set(node.as_bytes(), &bytes))
            .await;
        if let Err(e) = stored {
            warn!("storing {node}'s snapshot: {e}");
        }
        held.insert(node, snapshot);

        true
    }

    /// Every snapshot's number, this node's included.
    pub(crate) async fn numbers(&self) -> BTreeMap<DeviceKey, u64> {
        self.all()
            .await
            .iter()
            .map(|s| (s.node, s.number))
            .collect()
    }

    /// The snapshots newer than `numbers` says, or from nodes it lacks.
    pub(crate) async fn newer(&self, numbers: &BTreeMap<DeviceKey, u64>) -> Vec<Snapshot> {
        self.all()
            .await
            .into_iter()
            .filter(|s| numbers.get(&s.node).is_none_or(|n| s.number > *n))
            .collect()
    }

    /// This node's last snapshot and every listed node's.
    async fn all(&self) -> Vec<Snapshot> {
        let own = self.own.lock().await.as_ref().map(|(_, s)| s.clone());
        let held: Vec<Snapshot> = self.held.lock().await.values().cloned().collect();
        let mut all = Vec::new();
        for snapshot in own.into_iter().chain(held) {
            if snapshot.node == self.key.public() || self.devices.contains(snapshot.node).await {
                all.push(snapshot);
            }
        }

        all
    }

    /// The key of another node, given as its key or its name.
    pub(crate) async fn node(&self, node: &str) -> Result<DeviceKey, String> {
        if let Ok(key) = node.parse::<DeviceKey>() {
            return match self.devices.contains(key).await && key != self.key.public() {
                true => Ok(key),
                false => Err(format!("{node} isn't another of your devices")),
            };
        }
        let mut found = Vec::new();
        for snapshot in self.all().await {
            let named = serde_json::from_slice::<NodeInfo>(&snapshot.body)
                .is_ok_and(|info| info.name == node);
            if named && snapshot.node != self.key.public() {
                found.push(snapshot.node);
            }
        }

        match found.as_slice() {
            [key] => Ok(*key),
            [] => Err(format!("none of your other nodes is called {node}")),
            _ => Err(format!(
                "more than one of your nodes is called {node}; use its key"
            )),
        }
    }

    /// A node's name, from its newest snapshot.
    pub(crate) async fn name(&self, key: DeviceKey) -> Option<String> {
        let held = self.held.lock().await;
        let snapshot = held.get(&key)?;

        serde_json::from_slice::<NodeInfo>(&snapshot.body)
            .ok()
            .map(|info| info.name)
    }

    /// This node, fresh, then every listed node's newest snapshot.
    pub(crate) async fn list(&self) -> Result<Listing, ErrorBody> {
        let now = now_ms();
        let mut nodes = vec![DirectoryNode {
            key: self.key.public().to_string(),
            this: true,
            online: true,
            at: now as i64,
            info: self.info().await?,
        }];
        for snapshot in self.all().await {
            if snapshot.node == self.key.public() {
                continue;
            }
            let Ok(info) = serde_json::from_slice(&snapshot.body) else {
                continue;
            };
            nodes.push(DirectoryNode {
                key: snapshot.node.to_string(),
                this: false,
                online: now.saturating_sub(snapshot.number) < ONLINE.as_millis() as u64,
                at: snapshot.number as i64,
                info,
            });
        }

        Ok(Listing { nodes })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_millis() as u64
}
