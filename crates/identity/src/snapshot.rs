//! A node's snapshot of itself for the session directory
//! (docs/architecture/networking.md#the-session-directory-and-presence): bytes only that
//! node writes, signed with its device key and numbered upwards.

use iroh_base::Signature;
use serde::{Deserialize, Serialize};

use crate::{DeviceKey, DeviceSecret};

const CONTEXT: &[u8] = b"hame snapshot v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub node: DeviceKey,
    /// Higher in each newer snapshot from the same node.
    pub number: u64,
    /// What the node says about itself, as `hame-proto` encodes it.
    pub body: Vec<u8>,
    signature: Signature,
}

impl Snapshot {
    pub fn sign(key: &DeviceSecret, number: u64, body: Vec<u8>) -> Self {
        let node = key.public();
        let signature = key.sign(&signed_bytes(&node, number, &body));

        Self {
            node,
            number,
            body,
            signature,
        }
    }

    pub fn verifies(&self) -> bool {
        let message = signed_bytes(&self.node, self.number, &self.body);
        self.node.verify(&message, &self.signature).is_ok()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        postcard::to_stdvec(self).expect("snapshots serialize")
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, postcard::Error> {
        postcard::from_bytes(bytes)
    }
}

fn signed_bytes(node: &DeviceKey, number: u64, body: &[u8]) -> Vec<u8> {
    [CONTEXT, node.as_bytes(), &number.to_be_bytes(), body].concat()
}
