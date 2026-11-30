//! The model lists providers' APIs last reported, cached so a turn doesn't ask every time
//! and works offline. Removed with their provider.

use hame_proto::control::provider::ModelInfo;
use rusqlite::{OptionalExtension, Row, params};

use crate::StoreError;
use crate::db::sql::FromRow;
use crate::store::Tx;

/// The `models` columns [`ModelInfo::from_row`] reads.
const COLUMNS: &str = "id, display_name, context_window, max_output_tokens, reasoning_levels";

/// Cached model lists, by provider.
#[derive(Debug)]
pub struct Models<'t>(pub(crate) &'t Tx<'t>);

impl Models<'_> {
    /// A provider's cached models, by id.
    pub fn list(&self, provider: &str) -> Result<Vec<ModelInfo>, StoreError> {
        let mut stmt = self.0.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM models WHERE provider = ?1 ORDER BY id"
        ))?;
        let rows = stmt.query_map([provider], ModelInfo::from_row)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    pub fn get(&self, provider: &str, id: &str) -> Result<Option<ModelInfo>, StoreError> {
        self.0
            .conn
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM models WHERE provider = ?1 AND id = ?2"
            ))?
            .query_row([provider, id], ModelInfo::from_row)
            .optional()
            .map_err(Into::into)
    }

    /// When `provider`'s list was last fetched, if ever.
    pub fn fetched_at(&self, provider: &str) -> Result<Option<i64>, StoreError> {
        self.0
            .conn
            .query_row(
                "SELECT models_fetched_at FROM providers WHERE name = ?1",
                [provider],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(Into::into)
    }

    /// Replaces `provider`'s cached list with `models`, fetched now.
    pub fn replace(&self, provider: &str, models: &[ModelInfo]) -> Result<(), StoreError> {
        let conn = self.0.conn;
        conn.execute("DELETE FROM models WHERE provider = ?1", [provider])?;
        for model in models {
            let levels = serde_json::to_string(&model.reasoning_levels)
                .expect("a list of strings serializes");
            conn.execute(
                "INSERT INTO models
                     (provider, id, display_name, context_window, max_output_tokens,
                      reasoning_levels)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    provider,
                    model.id,
                    model.display_name,
                    model.context_window,
                    model.max_output_tokens,
                    levels
                ],
            )?;
        }
        conn.execute(
            "UPDATE providers SET models_fetched_at = ?2 WHERE name = ?1",
            params![provider, self.0.now],
        )?;

        Ok(())
    }
}

impl FromRow for ModelInfo {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let levels: String = row.get("reasoning_levels")?;

        Ok(ModelInfo {
            id: row.get("id")?,
            display_name: row.get("display_name")?,
            context_window: row.get("context_window")?,
            max_output_tokens: row.get("max_output_tokens")?,
            reasoning_levels: serde_json::from_str(&levels).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?,
        })
    }
}
