//! The device list's signed operations (docs/architecture/identity.md#device-list), kept as
//! the bytes `hame-identity` encodes; checking them is its job.

use rusqlite::params;

use crate::StoreError;
use crate::store::Tx;

/// The device list's operations.
#[derive(Debug)]
pub struct DeviceOps<'t>(pub(crate) &'t Tx<'t>);

impl DeviceOps<'_> {
    /// Every operation, in the order accepted, so each comes after its parents.
    pub fn all(&self) -> Result<Vec<Vec<u8>>, StoreError> {
        let mut stmt = self
            .0
            .conn
            .prepare("SELECT operation FROM device_ops ORDER BY seq")?;
        let rows = stmt.query_map([], |row| row.get(0))?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Stores an accepted operation; one already stored is left as it is.
    pub fn add(&self, id: &[u8], operation: &[u8]) -> Result<(), StoreError> {
        self.0.conn.execute(
            "INSERT OR IGNORE INTO device_ops (id, operation) VALUES (?1, ?2)",
            params![id, operation],
        )?;

        Ok(())
    }
}

/// The last addresses each of your other nodes was reached at, so they're found again after
/// a restart on a network with no lookup.
#[derive(Debug)]
pub struct NodeAddresses<'t>(pub(crate) &'t Tx<'t>);

impl NodeAddresses<'_> {
    /// Every node's key and its addresses, comma-separated.
    pub fn all(&self) -> Result<Vec<(Vec<u8>, String)>, StoreError> {
        let mut stmt = self
            .0
            .conn
            .prepare("SELECT key, addrs FROM node_addresses")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Replaces a node's addresses.
    pub fn set(&self, key: &[u8], addrs: &str) -> Result<(), StoreError> {
        self.0.conn.execute(
            "INSERT INTO node_addresses (key, addrs) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET addrs = excluded.addrs",
            params![key, addrs],
        )?;

        Ok(())
    }
}

/// Each other node's newest snapshot for the session directory, as `hame-identity` encodes
/// it.
#[derive(Debug)]
pub struct NodeSnapshots<'t>(pub(crate) &'t Tx<'t>);

impl NodeSnapshots<'_> {
    pub fn all(&self) -> Result<Vec<Vec<u8>>, StoreError> {
        let mut stmt = self.0.conn.prepare("SELECT snapshot FROM node_snapshots")?;
        let rows = stmt.query_map([], |row| row.get(0))?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Replaces a node's snapshot.
    pub fn set(&self, key: &[u8], snapshot: &[u8]) -> Result<(), StoreError> {
        self.0.conn.execute(
            "INSERT INTO node_snapshots (key, snapshot) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET snapshot = excluded.snapshot",
            params![key, snapshot],
        )?;

        Ok(())
    }
}
