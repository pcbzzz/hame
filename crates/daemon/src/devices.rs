//! The device list on this machine (docs/architecture/identity.md#device-list): checked
//! with `hame-identity` and kept in the store. Clients sign changes; the daemon never holds
//! an admin key.

use std::collections::BTreeSet;
use std::sync::Arc;

use hame_identity::{Change, DeviceKey, DeviceKind, DeviceSecret, Log, OpId, Signed};
use hame_proto::control::device::{Device, Devices};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_store::{Store, StoreError};
use tokio::sync::Mutex;

#[derive(Debug)]
pub(crate) struct DeviceService {
    store: Arc<Store>,
    key: DeviceSecret,
    /// `None` until a network is started or joined. Held across a change's write, so two
    /// changes can't both build on the same state.
    log: Mutex<Option<Log>>,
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
        }
    }

    /// Whether `key` is one of the user's devices now.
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

        Ok(stored
            .iter()
            .map(|bytes| Signed::from_bytes(bytes).expect("stored operations were checked"))
            .collect())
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
