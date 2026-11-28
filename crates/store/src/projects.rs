//! Trusted projects: adding a project is trusting it (D57). Stored here, in the daemon,
//! never in the repo.

use hame_proto::control::config::ProjectInfo;
use rusqlite::{OptionalExtension, Row, params};

use crate::StoreError;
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
        let rows = stmt.query_map([], project)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Adds (trusts) a project by canonical path. Adding one already there returns it
    /// unchanged.
    pub fn add(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        self.0.conn.execute(
            "INSERT OR IGNORE INTO projects (path, added_at) VALUES (?1, ?2)",
            params![path, self.0.now],
        )?;

        self.existing(path)
    }

    /// Removes (stops trusting) a project.
    pub fn remove(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        let info = self.existing(path)?;
        self.0
            .conn
            .execute("DELETE FROM projects WHERE path = ?1", [path])?;

        Ok(info)
    }

    fn existing(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        self.0
            .conn
            .prepare_cached("SELECT path, added_at FROM projects WHERE path = ?1")?
            .query_row([path], project)
            .optional()?
            .ok_or_else(|| StoreError::ProjectNotFound(path.to_string()))
    }
}

fn project(row: &Row<'_>) -> rusqlite::Result<ProjectInfo> {
    Ok(ProjectInfo {
        path: row.get("path")?,
        added_at: row.get("added_at")?,
    })
}
