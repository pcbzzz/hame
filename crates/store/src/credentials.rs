//! Credential metadata: id, provider, label, a hint of the secret, and which one is the
//! default per provider. Secrets themselves are never stored here (the daemon keeps them
//! in the OS keychain or a private file).

use hame_proto::control::credential::{CredentialId, CredentialInfo};
use rusqlite::{Row, params};
use uuid::Uuid;

use crate::StoreError;
use crate::db::sql::FromRow;
use crate::store::{Read, Write};

impl FromRow for CredentialInfo {
    const TABLE: &str = "credentials";
    const COLUMNS: &str = "id, provider, label, hint, created_at, is_default";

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

impl Read<'_> {
    /// Every credential, grouped by provider, newest first. "Newest" is insertion order
    /// (rowid), not `created_at`: several can be added within one millisecond.
    pub fn credentials(&self) -> Result<Vec<CredentialInfo>, StoreError> {
        self.all("ORDER BY provider, rowid DESC", [])
    }

    pub fn credential(&self, id: &str) -> Result<Option<CredentialInfo>, StoreError> {
        self.one("WHERE id = ?1", [id])
    }

    fn existing_credential(&self, id: &str) -> Result<CredentialInfo, StoreError> {
        self.credential(id)?
            .ok_or_else(|| StoreError::CredentialNotFound(id.to_string()))
    }
}

impl Write<'_> {
    /// Records a credential's metadata under a new id like `anthropic-3fa2c1`. The first
    /// credential for a provider becomes its default.
    pub fn add_credential(
        &self,
        provider: &str,
        label: Option<String>,
        hint: &str,
    ) -> Result<CredentialInfo, StoreError> {
        let has_default: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM credentials WHERE provider = ?1 AND is_default)",
            [provider],
            |row| row.get(0),
        )?;
        let id = self.new_credential_id(provider)?;
        self.conn.execute(
            "INSERT INTO credentials (id, provider, label, hint, created_at, is_default)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, provider, label, hint, self.now, !has_default],
        )?;

        self.existing_credential(&id)
    }

    /// Removes a credential. If it was the default, the provider's newest remaining
    /// credential becomes the default. Returns the removed credential.
    pub fn remove_credential(&self, id: &str) -> Result<CredentialInfo, StoreError> {
        let info = self.existing_credential(id)?;
        self.conn
            .execute("DELETE FROM credentials WHERE id = ?1", [id])?;
        if info.is_default {
            self.conn.execute(
                "UPDATE credentials SET is_default = 1 WHERE id = (
                     SELECT id FROM credentials WHERE provider = ?1
                     ORDER BY rowid DESC LIMIT 1)",
                [&info.provider],
            )?;
        }

        Ok(info)
    }

    pub fn set_default_credential(&self, id: &str) -> Result<CredentialInfo, StoreError> {
        let info = self.existing_credential(id)?;
        self.conn.execute(
            "UPDATE credentials SET is_default = (id = ?1) WHERE provider = ?2",
            params![id, info.provider],
        )?;

        self.existing_credential(id)
    }

    /// A provider-prefixed id from the random end of a UUIDv7, never issued before.
    fn new_credential_id(&self, provider: &str) -> Result<CredentialId, StoreError> {
        loop {
            let random = Uuid::now_v7().simple().to_string();
            let id = format!("{provider}-{}", &random[random.len() - 6..]);
            let fresh = self.conn.execute(
                "INSERT OR IGNORE INTO credential_ids (id) VALUES (?1)",
                [&id],
            )? == 1;
            if fresh {
                return Ok(id);
            }
        }
    }
}
