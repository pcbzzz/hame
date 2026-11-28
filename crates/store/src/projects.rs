//! Trusted projects: adding a project is trusting it (D57). Stored here, in the daemon,
//! never in the repo.

use hame_proto::control::config::ProjectInfo;
use rusqlite::{OptionalExtension, Row, params};

use crate::StoreError;
use crate::db::sql::FromRow;
use crate::store::Tx;

/// Trusted projects.
#[derive(Debug)]
pub struct Projects<'t>(pub(crate) &'t Tx<'t>);

impl Projects<'_> {
    /// Trusted projects, by path.
    pub fn list(&self) -> Result<Vec<ProjectInfo>, StoreError> {
        let mut stmt = self
            .0
            .conn
            .prepare_cached("SELECT path, added_at FROM projects ORDER BY path")?;
        let rows = stmt.query_map([], ProjectInfo::from_row)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Adds (trusts) a project by canonical path. Adding one already there returns it
    /// unchanged.
    pub fn add(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        // `DO UPDATE` rather than `DO NOTHING`, so the existing row is returned too.
        self.0
            .conn
            .query_row(
                "INSERT INTO projects (path, added_at) VALUES (?1, ?2)
                 ON CONFLICT (path) DO UPDATE SET path = excluded.path
                 RETURNING path, added_at",
                params![path, self.0.now],
                ProjectInfo::from_row,
            )
            .map_err(Into::into)
    }

    /// Removes (stops trusting) a project.
    pub fn remove(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        self.0
            .conn
            .query_row(
                "DELETE FROM projects WHERE path = ?1 RETURNING path, added_at",
                [path],
                ProjectInfo::from_row,
            )
            .optional()?
            .ok_or_else(|| StoreError::ProjectNotFound(path.to_string()))
    }
}

impl FromRow for ProjectInfo {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(ProjectInfo {
            path: row.get("path")?,
            added_at: row.get("added_at")?,
        })
    }
}
