//! Catching up on the device list between two of your nodes: each says which operations it
//! has, and gets the ones it lacks. Operations go parents first, so each can be checked as
//! it arrives.

use std::collections::BTreeSet;
use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use crate::log::{OpId, Signed};

/// The connecting node's opening message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Have {
    pub ids: BTreeSet<OpId>,
    /// Where it can be reached now.
    pub addrs: Vec<SocketAddr>,
}

/// The answering node's reply: what the connecting node lacks, and what it wants back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Missing {
    pub ops: Vec<Signed>,
    pub want: BTreeSet<OpId>,
    pub addrs: Vec<SocketAddr>,
}
