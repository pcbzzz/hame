//! Your devices as clients see them (docs/architecture/identity.md): this machine's device
//! key, and the device list once a network exists. Clients sign changes with their admin
//! key; the daemon checks and keeps them.

use serde::{Deserialize, Serialize};

use super::Control;
use crate::rpc::Method;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    /// Runs a daemon and hosts sessions.
    Node,
    /// Drives sessions on nodes, such as a phone.
    Client,
}

/// This machine and the device list.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceStatus {}

impl Method for DeviceStatus {
    type Service = Control;
    const NAME: &'static str = "device.status";
    type Output = Devices;
}

/// Starts a network from this machine: `genesis` is the first operation of the device
/// list, naming this machine and signed by its new admin key. Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkCreate {
    /// The signed operation, postcard-encoded, then base64.
    pub genesis: String,
}

impl Method for NetworkCreate {
    type Service = Control;
    const NAME: &'static str = "network.create";
    type Output = Devices;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Devices {
    /// This machine's device key.
    pub key: String,
    /// The name it would join under: its host name.
    pub name: String,
    /// The network's user id, once one exists.
    pub user: Option<String>,
    pub devices: Vec<Device>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub key: String,
    pub name: String,
    pub kind: DeviceKind,
    pub admin: bool,
}
