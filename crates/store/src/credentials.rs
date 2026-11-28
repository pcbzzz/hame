//! Credential metadata: id, provider, label, a hint of the secret, and which one is the
//! default per provider. Secrets themselves are never stored here (the daemon keeps them
//! in the OS keychain or a private file).

use hame_proto::control::credential::{CredentialId, CredentialInfo};
use rusqlite::{OptionalExtension, Row, params};
use uuid::Uuid;

use crate::StoreError;
use crate::db::sql::FromRow;
use crate::store::Tx;

/// The `credentials` columns [`CredentialInfo::from_row`] reads.
const COLUMNS: &str = "id, provider, label, hint, created_at, is_default";

/// Provider credentials' metadata.
#[derive(Debug)]
pub struct Credentials<'t>(pub(crate) &'t Tx<'t>);

impl Credentials<'_> {
    /// Every credential, grouped by provider, newest first. "Newest" is insertion order
    /// (rowid), not `created_at`: several can be added within one millisecond.
    pub fn list(&self) -> Result<Vec<CredentialInfo>, StoreError> {
        let mut stmt = self.0.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM credentials ORDER BY provider, rowid DESC"
        ))?;
        let rows = stmt.query_map([], CredentialInfo::from_row)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    pub fn get(&self, id: &str) -> Result<Option<CredentialInfo>, StoreError> {
        self.0
            .conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM credentials WHERE id = ?1"))?
            .query_row([id], CredentialInfo::from_row)
            .optional()
            .map_err(Into::into)
    }

    /// Records a credential's metadata under a new id like `anthropic-3fa2c1`. The first
    /// credential for a provider becomes its default.
    pub fn add(
        &self,
        provider: &str,
        label: Option<String>,
        hint: &str,
    ) -> Result<CredentialInfo, StoreError> {
        let id = self.new_id(provider)?;

        self.0
            .conn
            .query_row(
                &format!(
                    "INSERT INTO credentials (id, provider, label, hint, created_at, is_default)
                     VALUES (?1, ?2, ?3, ?4, ?5, NOT EXISTS(
                         SELECT 1 FROM credentials WHERE provider = ?2 AND is_default))
                     RETURNING {COLUMNS}"
                ),
                params![id, provider, label, hint, self.0.now],
                CredentialInfo::from_row,
            )
            .map_err(Into::into)
    }

    /// Removes a credential. If it was the default, the provider's newest remaining
    /// credential becomes the default. Returns the removed credential.
    pub fn remove(&self, id: &str) -> Result<CredentialInfo, StoreError> {
        let conn = self.0.conn;
        let removed = conn
            .query_row(
                &format!("DELETE FROM credentials WHERE id = ?1 RETURNING {COLUMNS}"),
                [id],
                CredentialInfo::from_row,
            )
            .optional()?
            .ok_or_else(|| StoreError::CredentialNotFound(id.to_string()))?;

        if removed.is_default {
            conn.execute(
                "UPDATE credentials SET is_default = 1 WHERE id = (
                     SELECT id FROM credentials WHERE provider = ?1
                     ORDER BY rowid DESC LIMIT 1)",
                [&removed.provider],
            )?;
        }

        Ok(removed)
    }

    /// Makes a credential its provider's default, and the provider's others not.
    pub fn set_default(&self, id: &str) -> Result<CredentialInfo, StoreError> {
        let mut stmt = self.0.conn.prepare_cached(&format!(
            "UPDATE credentials SET is_default = (id = ?1)
             WHERE provider = (SELECT provider FROM credentials WHERE id = ?1)
             RETURNING {COLUMNS}"
        ))?;
        let updated = stmt
            .query_map([id], CredentialInfo::from_row)?
            .collect::<Result<Vec<_>, _>>()?;

        updated
            .into_iter()
            .find(|credential| credential.id == id)
            .ok_or_else(|| StoreError::CredentialNotFound(id.to_string()))
    }

    /// A provider-prefixed id from the random end of a UUIDv7, never issued before.
    fn new_id(&self, provider: &str) -> Result<CredentialId, StoreError> {
        loop {
            let random = Uuid::now_v7().simple().to_string();
            let id = format!("{provider}-{}", &random[random.len() - 6..]);
            let fresh = self.0.conn.execute(
                "INSERT OR IGNORE INTO credential_ids (id) VALUES (?1)",
                [&id],
            )? == 1;
            if fresh {
                return Ok(id);
            }
        }
    }
}

impl FromRow for CredentialInfo {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(CredentialInfo {
            id: row.get("id")?,
            provider: row.get("provider")?,
            label: row.get("label")?,
            hint: row.get("hint")?,
            created_at: row.get("created_at")?,
            is_default: row.get("is_default")?,
        })
    }
}
