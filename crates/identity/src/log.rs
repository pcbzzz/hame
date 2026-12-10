//! The device list as a log of signed operations (docs/architecture/identity.md#device-list).
//!
//! An operation is valid when its signature checks, its parents are known, and its signer is
//! the admin key of a device added, and not revoked, before it. A valid operation counts
//! unless its signer has been revoked by an operation that doesn't build on it; revocations
//! themselves always count, so two admins that revoke each other are both out.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use hame_proto::control::device::DeviceKind;
use iroh_base::PublicKey;
use serde::{Deserialize, Serialize};

use crate::admin::{AdminKey, AdminSigner};

/// An operation's id: the hash of its signed encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OpId([u8; 32]);

/// Your identity: the hash of the first admin key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UserId([u8; 32]);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub key: PublicKey,
    pub name: String,
    pub kind: DeviceKind,
    /// Set when the device is an admin.
    pub admin: Option<AdminKey>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    /// The first operation: the first device, signed by its own admin key.
    Genesis(Device),
    Add(Device),
    Revoke(PublicKey),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    /// The operations this one builds on: every head of the log its signer had.
    pub parents: BTreeSet<OpId>,
    pub change: Change,
    pub signer: AdminKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    pub operation: Operation,
    #[serde(with = "crate::fixed")]
    signature: [u8; 64],
}

impl Operation {
    pub fn sign(self, signer: &dyn AdminSigner) -> Result<Signed, String> {
        let signature = signer.sign(&self.bytes())?;

        Ok(Signed {
            operation: self,
            signature,
        })
    }

    fn bytes(&self) -> Vec<u8> {
        postcard::to_stdvec(self).expect("operations always encode")
    }
}

impl Signed {
    /// The encoding it's stored and sent in.
    pub fn to_bytes(&self) -> Vec<u8> {
        postcard::to_stdvec(self).expect("operations always encode")
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, LogError> {
        postcard::from_bytes(bytes).map_err(|_| LogError::Unreadable)
    }

    pub fn id(&self) -> OpId {
        let bytes = postcard::to_stdvec(self).expect("operations always encode");

        OpId(*blake3::hash(&bytes).as_bytes())
    }

    fn verifies(&self) -> bool {
        self.operation
            .signer
            .verifies(&self.operation.bytes(), &self.signature)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LogError {
    #[error("it isn't an encoded operation")]
    Unreadable,
    #[error("the signature doesn't match the signer")]
    BadSignature,
    #[error("it builds on operations this log doesn't have")]
    MissingParents,
    #[error("a log has one genesis, with no parents, signed by its device's admin key")]
    BadGenesis,
    #[error("its signer isn't an admin at that point in the log")]
    NotAnAdmin,
}

/// The device list: every valid operation, from the genesis.
#[derive(Debug, Clone)]
pub struct Log {
    user: UserId,
    ops: BTreeMap<OpId, Signed>,
    /// Each operation's ancestors, itself excluded.
    ancestors: HashMap<OpId, BTreeSet<OpId>>,
}

impl OpId {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Display for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl UserId {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Log {
    /// Starts a log from its genesis.
    pub fn new(genesis: Signed) -> Result<Self, LogError> {
        let Change::Genesis(device) = &genesis.operation.change else {
            return Err(LogError::BadGenesis);
        };
        if !genesis.operation.parents.is_empty() || device.admin != Some(genesis.operation.signer) {
            return Err(LogError::BadGenesis);
        }
        if !genesis.verifies() {
            return Err(LogError::BadSignature);
        }
        let user = UserId(*blake3::hash(genesis.operation.signer.as_bytes()).as_bytes());
        let id = genesis.id();

        Ok(Self {
            user,
            ops: BTreeMap::from([(id, genesis)]),
            ancestors: HashMap::from([(id, BTreeSet::new())]),
        })
    }

    pub fn user(&self) -> UserId {
        self.user
    }

    /// Adds an operation another device signed, or this one did.
    pub fn insert(&mut self, op: Signed) -> Result<OpId, LogError> {
        let id = op.id();
        if self.ops.contains_key(&id) {
            return Ok(id);
        }
        if !op.verifies() {
            return Err(LogError::BadSignature);
        }
        if matches!(op.operation.change, Change::Genesis(_)) {
            return Err(LogError::BadGenesis);
        }
        let mut ancestors = BTreeSet::new();
        for parent in &op.operation.parents {
            let Some(theirs) = self.ancestors.get(parent) else {
                return Err(LogError::MissingParents);
            };
            ancestors.insert(*parent);
            ancestors.extend(theirs);
        }
        if op.operation.parents.is_empty() {
            return Err(LogError::MissingParents);
        }
        if self
            .signer_device(&op.operation.signer, &ancestors)
            .is_none()
        {
            return Err(LogError::NotAnAdmin);
        }

        self.ops.insert(id, op);
        self.ancestors.insert(id, ancestors);

        Ok(id)
    }

    /// Every operation's id.
    pub fn ids(&self) -> BTreeSet<OpId> {
        self.ops.keys().copied().collect()
    }

    /// The operations no other builds on: the parents of the next one signed here.
    pub fn heads(&self) -> BTreeSet<OpId> {
        let built_on: BTreeSet<&OpId> = self
            .ops
            .values()
            .flat_map(|op| &op.operation.parents)
            .collect();

        self.ops
            .keys()
            .filter(|id| !built_on.contains(id))
            .copied()
            .collect()
    }

    /// The devices that belong to you now: added by an operation that counts, and not
    /// revoked.
    pub fn devices(&self) -> Vec<&Device> {
        let mut state = State::new(self);
        let counted: Vec<OpId> = self
            .ops
            .keys()
            .copied()
            .filter(|id| state.counts(*id))
            .collect();
        let revoked: BTreeSet<PublicKey> = counted
            .iter()
            .filter_map(|id| match &self.ops[id].operation.change {
                Change::Revoke(key) => Some(*key),
                _ => None,
            })
            .collect();

        counted
            .iter()
            .filter_map(|id| match &self.ops[id].operation.change {
                Change::Genesis(device) | Change::Add(device) => Some(device),
                Change::Revoke(_) => None,
            })
            .filter(|device| !revoked.contains(&device.key))
            .collect()
    }

    /// The add (or genesis) among `within` that made `signer` a device's admin key.
    fn signer_device(
        &self,
        signer: &AdminKey,
        within: &BTreeSet<OpId>,
    ) -> Option<(OpId, PublicKey)> {
        within
            .iter()
            .find_map(|id| match &self.ops[id].operation.change {
                Change::Genesis(device) | Change::Add(device) if device.admin == Some(*signer) => {
                    Some((*id, device.key))
                }
                _ => None,
            })
    }
}

/// Which operations count, worked out once per question and memoized. An operation's
/// standing depends on revocations anywhere in the log, so it can't be settled on insert.
struct State<'a> {
    log: &'a Log,
    counts: HashMap<OpId, bool>,
    /// Operations being decided, so a cycle of revocations settles as "doesn't count".
    deciding: BTreeSet<OpId>,
}

impl<'a> State<'a> {
    fn new(log: &'a Log) -> Self {
        Self {
            log,
            counts: HashMap::new(),
            deciding: BTreeSet::new(),
        }
    }

    fn counts(&mut self, id: OpId) -> bool {
        if let Some(counts) = self.counts.get(&id) {
            return *counts;
        }
        if !self.deciding.insert(id) {
            return false;
        }
        let counts = self.decide(id);
        self.deciding.remove(&id);
        self.counts.insert(id, counts);

        counts
    }

    fn decide(&mut self, id: OpId) -> bool {
        let log = self.log;
        let op = &log.ops[&id].operation;
        if matches!(op.change, Change::Genesis(_)) {
            return true;
        }
        let ancestors = &log.ancestors[&id];
        let Some((added_by, signer)) = log.signer_device(&op.signer, ancestors) else {
            return false;
        };
        if !self.counts(added_by) {
            return false;
        }

        let revocations: Vec<OpId> = log
            .ops
            .iter()
            .filter(|(_, other)| other.operation.change == Change::Revoke(signer))
            .map(|(other, _)| *other)
            .collect();
        for revocation in revocations {
            let before = ancestors.contains(&revocation);
            let builds_on_this = log.ancestors[&revocation].contains(&id);
            let voids = before || (!builds_on_this && !matches!(op.change, Change::Revoke(_)));
            if voids && self.counts(revocation) {
                return false;
            }
        }

        true
    }
}
