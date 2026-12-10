//! Catching up between two of your nodes on the device list and the session directory: each
//! says which operations and snapshot numbers it has, and gets what it lacks. Operations go
//! parents first, so each can be checked as it arrives.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use crate::log::{OpId, Signed};
use crate::{DeviceKey, Snapshot};

/// The connecting node's opening message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Have {
    pub ids: BTreeSet<OpId>,
    /// The number of the snapshot held from each node.
    pub snapshots: BTreeMap<DeviceKey, u64>,
    /// Where it can be reached now.
    pub addrs: Vec<SocketAddr>,
}

/// The answering node's reply: what the connecting node lacks, and what it wants back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Missing {
    pub ops: Vec<Signed>,
    pub want: BTreeSet<OpId>,
    /// Snapshots the connecting node lacks or holds older.
    pub snapshots: Vec<Snapshot>,
    /// The answering node's snapshot numbers, so it gets back the newer ones.
    pub numbers: BTreeMap<DeviceKey, u64>,
    pub addrs: Vec<SocketAddr>,
}

/// The connecting node's last message: what the answering node wanted or lacked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Back {
    pub ops: Vec<Signed>,
    pub snapshots: Vec<Snapshot>,
}
