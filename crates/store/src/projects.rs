//! Trusted projects: adding a project is trusting it (D57). Stored here, in the daemon,
//! never in the repo.

use hame_proto::control::config::ProjectInfo;
use rusqlite::{Row, params};

use crate::StoreError;
use crate::db::sql::FromRow;
use crate::store::sealed::Tx;
use crate::store::{View, Write};

impl FromRow for ProjectInfo {
    const TABLE: &str = "projects";
    const COLUMNS: &str = "path, added_at";

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(ProjectInfo {
            path: row.get("path")?,
            added_at: row.get("added_at")?,
        })
    }
}

/// Trusted projects.
#[derive(Debug)]
pub struct Projects<'t, V>(pub(crate) &'t V);

impl<V: View> Projects<'_, V> {
    /// Trusted projects, by path.
    pub fn list(&self) -> Result<Vec<ProjectInfo>, StoreError> {
        self.0.all("ORDER BY path", [])
    }

    fn existing(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        self.0
            .one("WHERE path = ?1", [path])?
            .ok_or_else(|| StoreError::ProjectNotFound(path.to_string()))
    }
}

impl Projects<'_, Write<'_>> {
    /// Adds (trusts) a project by canonical path. Adding one already there returns it
    /// unchanged.
    pub fn add(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        self.0.conn().execute(
            "INSERT OR IGNORE INTO projects (path, added_at) VALUES (?1, ?2)",
            params![path, self.0.now],
        )?;

        self.existing(path)
    }

    /// Removes (stops trusting) a project.
    pub fn remove(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        let info = self.existing(path)?;
        self.0
            .conn()
            .execute("DELETE FROM projects WHERE path = ?1", [path])?;

        Ok(info)
    }
}
