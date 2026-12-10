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
