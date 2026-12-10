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
    /// The operations a change signed now builds on, as `hame-identity` encodes them
    /// (postcard, then base64).
    pub heads: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub key: String,
    pub name: String,
    pub kind: DeviceKind,
    pub admin: bool,
}

/// Invites a device: streams the link, then the joining device's request once it connects;
/// ends once it has joined, or when cancelled or the link expires. Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PairInvite {}

impl Method for PairInvite {
    type Service = Control;
    const NAME: &'static str = "pair.invite";
    type Output = crate::rpc::Done;
}

impl crate::rpc::Streaming for PairInvite {
    type Item = Invitation;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Invitation {
    /// `hame:pair/<key>/<token>`, single-use, valid for ten minutes.
    Link { link: String },
    /// A device used the link. The client shows `code` for you to compare, then signs the
    /// add and sends it with `pair.approve`.
    Request {
        id: String,
        code: String,
        /// The device to add, as `hame-identity` encodes it (postcard, then base64).
        device: String,
        /// The operations the add builds on, encoded the same way.
        parents: String,
    },
}

/// Approves a request from `pair.invite` with the signed add (postcard, then base64).
/// Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairApprove {
    pub id: String,
    pub operation: String,
}

impl Method for PairApprove {
    type Service = Control;
    const NAME: &'static str = "pair.approve";
    type Output = crate::rpc::Done;
}

/// Joins the network a link invites to: streams the code to compare, and ends once an admin
/// approved. Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkJoin {
    pub link: String,
    pub name: String,
    /// This device's admin key, if it should be an admin (postcard, then base64).
    pub admin: Option<String>,
}

impl Method for NetworkJoin {
    type Service = Control;
    const NAME: &'static str = "network.join";
    type Output = crate::rpc::Done;
}

impl crate::rpc::Streaming for NetworkJoin {
    type Item = JoinCode;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinCode {
    pub code: String,
}

/// Removes a device for good with the revocation a client signed (postcard, then base64).
/// Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRevoke {
    pub operation: String,
}

impl Method for DeviceRevoke {
    type Service = Control;
    const NAME: &'static str = "device.revoke";
    type Output = crate::rpc::Done;
}
