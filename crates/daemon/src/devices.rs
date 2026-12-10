//! The device list on this machine (docs/architecture/identity.md#device-list): checked
//! with `hame-identity` and kept in the store. Clients sign changes; the daemon never holds
//! an admin key.

use std::sync::Arc;

use base64::Engine;
use hame_identity::{Change, DeviceKey, DeviceKind, DeviceSecret, Log, Signed};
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

    pub(crate) fn key(&self) -> DeviceSecret {
        self.key.clone()
    }

    /// Whether `key` is one of the user's devices now.
    pub(crate) async fn contains(&self, key: DeviceKey) -> bool {
        let log = self.log.lock().await;

        log.iter()
            .flat_map(|log| log.devices())
            .any(|device| device.key == key)
    }

    /// Starts a network whose genesis names this machine as a node.
    pub(crate) async fn create(&self, genesis: &str) -> Result<Devices, ErrorBody> {
        let invalid = |message: String| ErrorBody::new(ErrorCode::InvalidParams, message);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(genesis)
            .map_err(|e| invalid(format!("not base64: {e}")))?;
        let genesis = Signed::from_bytes(&bytes).map_err(|e| invalid(e.to_string()))?;
        match &genesis.operation.change {
            Change::Genesis(device)
                if device.key == self.key.public() && device.kind == DeviceKind::Node => {}
            _ => {
                return Err(invalid(
                    "the genesis must name this machine as a node".into(),
                ));
            }
        }
        let id = genesis.id();
        let log = Log::new(genesis.clone()).map_err(|e| invalid(e.to_string()))?;

        let mut current = self.log.lock().await;
        if current.is_some() {
            return Err(invalid("this machine already belongs to a network".into()));
        }
        self.store
            .write(move |w| w.device_ops().add(id.as_bytes(), &bytes))
            .await?;
        *current = Some(log);

        Ok(Self::describe(&self.key, &current))
    }
}
