//! Trusted projects: adding a project is trusting it (D57). Stored here, in the daemon,
//! never in the repo.

use hame_proto::control::config::ProjectInfo;
use rusqlite::{Row, params};

use crate::StoreError;
use crate::db::sql::FromRow;
use crate::store::{Read, Write};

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

impl Read<'_> {
    /// Trusted projects, by path.
    pub fn projects(&self) -> Result<Vec<ProjectInfo>, StoreError> {
        self.all("ORDER BY path", [])
    }

    fn existing_project(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        self.one("WHERE path = ?1", [path])?
            .ok_or_else(|| StoreError::ProjectNotFound(path.to_string()))
    }
}

impl Write<'_> {
    /// Adds (trusts) a project by canonical path. Adding one already there returns it
    /// unchanged.
    pub fn add_project(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO projects (path, added_at) VALUES (?1, ?2)",
            params![path, self.now],
        )?;

        self.existing_project(path)
    }

    /// Removes (stops trusting) a project.
    pub fn remove_project(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        let info = self.existing_project(path)?;
        self.conn
            .execute("DELETE FROM projects WHERE path = ?1", [path])?;

        Ok(info)
    }
}
