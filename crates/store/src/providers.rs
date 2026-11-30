//! Providers: one account each, by name (docs/architecture/providers.md). Secrets are never
//! stored here; the daemon keeps them in the OS keychain or a private file.

use hame_proto::control::provider::{ProviderInfo, ProviderType};
use rusqlite::{OptionalExtension, Row, params};

use crate::StoreError;
use crate::db::sql::{FromRow, Named};
use crate::store::Tx;

/// The `providers` columns [`ProviderInfo::from_row`] reads.
const COLUMNS: &str = "name, type, url, hint, added_at";

/// The providers added.
#[derive(Debug)]
pub struct Providers<'t>(pub(crate) &'t Tx<'t>);

impl Providers<'_> {
    /// Every provider, oldest first.
    pub fn list(&self) -> Result<Vec<ProviderInfo>, StoreError> {
        let mut stmt = self
            .0
            .conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM providers ORDER BY rowid"))?;
        let rows = stmt.query_map([], ProviderInfo::from_row)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    pub fn get(&self, name: &str) -> Result<Option<ProviderInfo>, StoreError> {
        self.0
            .conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM providers WHERE name = ?1"))?
            .query_row([name], ProviderInfo::from_row)
            .optional()
            .map_err(Into::into)
    }

    /// Adds a provider. A name already in use is refused.
    pub fn add(
        &self,
        name: &str,
        provider_type: ProviderType,
        url: Option<&str>,
        hint: Option<&str>,
    ) -> Result<ProviderInfo, StoreError> {
        self.0
            .conn
            .query_row(
                &format!(
                    "INSERT INTO providers (name, type, url, hint, added_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (name) DO NOTHING
                     RETURNING {COLUMNS}"
                ),
                params![name, Named(provider_type), url, hint, self.0.now],
                ProviderInfo::from_row,
            )
            .optional()?
            .ok_or_else(|| StoreError::ProviderExists(name.to_string()))
    }

    /// Removes a provider and returns it.
    pub fn remove(&self, name: &str) -> Result<ProviderInfo, StoreError> {
        self.0
            .conn
            .query_row(
                &format!("DELETE FROM providers WHERE name = ?1 RETURNING {COLUMNS}"),
                [name],
                ProviderInfo::from_row,
            )
            .optional()?
            .ok_or_else(|| StoreError::ProviderNotFound(name.to_string()))
    }
}

impl FromRow for ProviderInfo {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(ProviderInfo {
            name: row.get("name")?,
            provider_type: row.get::<_, Named<ProviderType>>("type")?.0,
            url: row.get("url")?,
            hint: row.get("hint")?,
            added_at: row.get("added_at")?,
        })
    }
}
