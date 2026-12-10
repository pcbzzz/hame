//! The device list on this machine (docs/architecture/identity.md#device-list): checked
//! with `hame-identity` and kept in the store. Clients sign changes; the daemon never holds
//! an admin key.

use std::collections::BTreeSet;
use std::sync::Arc;

use hame_identity::{
    Change, DeviceKey, DeviceKind, DeviceSecret, Log, OpId, Signed, UserId, to_text,
};
use hame_proto::control::device::{Device, Devices};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_store::{Store, StoreError};
use tokio::sync::{Mutex, watch};

#[derive(Debug)]
pub(crate) struct DeviceService {
    store: Arc<Store>,
    key: DeviceSecret,
    /// `None` until a network is started or joined. Held across a change's write, so two
    /// changes can't both build on the same state.
    log: Mutex<Option<Log>>,
    /// Ticks after every change, so connections from revoked devices can be closed.
    changes: watch::Sender<()>,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("{0}")]
    Store(#[from] StoreError),
    #[error("a stored device list operation: {0}")]
    Invalid(#[from] hame_identity::LogError),
}

impl DeviceService {
    /// Rebuilds the device list from the store.
    pub(crate) async fn open(store: Arc<Store>, key: DeviceSecret) -> Result<Self, LoadError> {
        let stored = store.read(|r| r.device_ops().all()).await?;
        let mut ops = stored.iter().map(|bytes| Signed::from_bytes(bytes));
        let log = match ops.next() {
            Some(genesis) => {
                let mut log = Log::new(genesis?)?;
                for op in ops {
                    log.insert(op?)?;
                }
                Some(log)
            }
            None => None,
        };

        Ok(Self {
            store,
            key,
            log: Mutex::new(log),
            changes: watch::Sender::new(()),
        })
    }

    pub(crate) async fn status(&self) -> Devices {
        let log = self.log.lock().await;
        Self::describe(&self.key, &log)
    }

    fn describe(key: &DeviceSecret, log: &Option<Log>) -> Devices {
        let devices = log
            .iter()
            .flat_map(|log| log.devices())
            .map(|device| Device {
                key: device.key.to_string(),
                name: device.name.clone(),
                kind: device.kind,
                admin: device.admin.is_some(),
            });

        Devices {
            key: key.public().to_string(),
            name: hame_platform::machine::name(),
            user: log.as_ref().map(|log| log.user().to_string()),
            devices: devices.collect(),
            heads: to_text(&log.as_ref().map(Log::heads).unwrap_or_default()),
        }
    }

    /// Whether `key` is one of the user's devices now.
    /// The network's user id; `None` outside a network.
    pub(crate) async fn user(&self) -> Option<UserId> {
        self.log.lock().await.as_ref().map(Log::user)
    }

    pub(crate) async fn contains(&self, key: DeviceKey) -> bool {
        let log = self.log.lock().await;

        log.iter()
            .flat_map(|log| log.devices())
            .any(|device| device.key == key)
    }

    /// The operations a change made now would build on; `None` outside a network.
    pub(crate) async fn heads(&self) -> Option<BTreeSet<OpId>> {
        self.log.lock().await.as_ref().map(Log::heads)
    }

    /// Ticks after every change to the device list.
    pub(crate) fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// Removes another device with a revocation a client signed.
    pub(crate) async fn revoke(&self, op: Signed) -> Result<(), ErrorBody> {
        let Change::Revoke(key) = op.operation.change else {
            return Err(invalid("not a revocation"));
        };
        if key == self.key.public() {
            return Err(invalid("remove this machine from another of your devices"));
        }
        if !self.contains(key).await {
            return Err(invalid("that device isn't in your network"));
        }

        self.change(op).await.map(|_| ())
    }

    /// Checks and stores a change, returning every operation in accepted order.
    pub(crate) async fn change(&self, op: Signed) -> Result<Vec<Signed>, ErrorBody> {
        let mut current = self.log.lock().await;
        let log = current
            .as_mut()
            .ok_or_else(|| invalid("this machine isn't in a network"))?;
        let mut next = log.clone();
        let id = next
            .insert(op.clone())
            .map_err(|e| invalid(e.to_string()))?;

        let bytes = op.to_bytes();
        let stored = self
            .store
            .write(move |w| {
                w.device_ops().add(id.as_bytes(), &bytes)?;
                w.device_ops().all()
            })
            .await?;
        *log = next;
        self.changes.send_replace(());

        Ok(stored
            .iter()
            .map(|bytes| Signed::from_bytes(bytes).expect("stored operations were checked"))
            .collect())
    }

    /// Every operation's id; empty outside a network.
    pub(crate) async fn ids(&self) -> BTreeSet<OpId> {
        self.log
            .lock()
            .await
            .as_ref()
            .map(Log::ids)
            .unwrap_or_default()
    }

    /// The operations whose id `keep` accepts, parents first.
    pub(crate) async fn ops(
        &self,
        keep: impl Fn(&OpId) -> bool,
    ) -> Result<Vec<Signed>, StoreError> {
        let stored = self.store.read(|r| r.device_ops().all()).await?;

        Ok(stored
            .iter()
            .map(|bytes| Signed::from_bytes(bytes).expect("stored operations were checked"))
            .filter(|op| keep(&op.id()))
            .collect())
    }

    /// The other nodes in the device list.
    pub(crate) async fn nodes(&self) -> Vec<DeviceKey> {
        let log = self.log.lock().await;

        log.iter()
            .flat_map(|log| log.devices())
            .filter(|d| d.kind == DeviceKind::Node && d.key != self.key.public())
            .map(|d| d.key)
            .collect()
    }

    /// Adds operations another node had, parents first; returns how many were new.
    pub(crate) async fn merge(&self, ops: Vec<Signed>) -> Result<usize, ErrorBody> {
        let mut current = self.log.lock().await;
        let log = current
            .as_mut()
            .ok_or_else(|| invalid("this machine isn't in a network"))?;
        let mut next = log.clone();
        let mut new = Vec::new();
        for op in ops {
            let id = op.id();
            if next.ids().contains(&id) {
                continue;
            }
            next.insert(op.clone())
                .map_err(|e| invalid(e.to_string()))?;
            new.push((id, op.to_bytes()));
        }

        let count = new.len();
        self.store
            .write(move |w| {
                new.iter()
                    .try_for_each(|(id, bytes)| w.device_ops().add(id.as_bytes(), bytes))
            })
            .await?;
        *log = next;
        if count > 0 {
            self.changes.send_replace(());
        }

        Ok(count)
    }

    /// Joins a network from the operations an inviting node sent, which must add this one.
    pub(crate) async fn join(&self, ops: Vec<Signed>) -> Result<Devices, ErrorBody> {
        let mut ops = ops.into_iter();
        let genesis = ops
            .next()
            .ok_or_else(|| invalid("the device list is empty"))?;
        let mut log = Log::new(genesis.clone()).map_err(|e| invalid(e.to_string()))?;
        let mut stored = vec![(genesis.id(), genesis.to_bytes())];
        for op in ops {
            let id = log.insert(op.clone()).map_err(|e| invalid(e.to_string()))?;
            stored.push((id, op.to_bytes()));
        }
        if !log.devices().iter().any(|d| d.key == self.key.public()) {
            return Err(invalid("the device list doesn't include this machine"));
        }

        let mut current = self.log.lock().await;
        if current.is_some() {
            return Err(invalid("this machine already belongs to a network"));
        }
        self.store
            .write(move |w| {
                stored
                    .iter()
                    .try_for_each(|(id, bytes)| w.device_ops().add(id.as_bytes(), bytes))
            })
            .await?;
        *current = Some(log);

        Ok(Self::describe(&self.key, &current))
    }

    /// Starts a network whose genesis names this machine as a node.
    pub(crate) async fn create(&self, genesis: Signed) -> Result<Devices, ErrorBody> {
        let bytes = genesis.to_bytes();
        match &genesis.operation.change {
            Change::Genesis(device)
                if device.key == self.key.public() && device.kind == DeviceKind::Node => {}
            _ => {
                return Err(invalid("the genesis must name this machine as a node"));
            }
        }
        let id = genesis.id();
        let log = Log::new(genesis.clone()).map_err(|e| invalid(e.to_string()))?;

        let mut current = self.log.lock().await;
        if current.is_some() {
            return Err(invalid("this machine already belongs to a network"));
        }
        self.store
            .write(move |w| w.device_ops().add(id.as_bytes(), &bytes))
            .await?;
        *current = Some(log);

        Ok(Self::describe(&self.key, &current))
    }
}

fn invalid(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidParams, message)
}
