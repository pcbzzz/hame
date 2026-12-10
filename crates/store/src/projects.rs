//! Trusted projects: adding a project is trusting it (D57). Stored here, in the daemon,
//! never in the repo.

use hame_proto::control::config::ProjectInfo;
use rusqlite::{OptionalExtension, Row, params};
use uuid::Uuid;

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
            .prepare_cached("SELECT path, id, added_at FROM projects ORDER BY path")?;
        let rows = stmt.query_map([], ProjectInfo::from_row)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Adds (trusts) a project by canonical path under a new id. Adding one already there
    /// returns it unchanged.
    pub fn add(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        // `DO UPDATE` rather than `DO NOTHING`, so the existing row is returned too.
        self.0
            .conn
            .query_row(
                "INSERT INTO projects (path, id, added_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (path) DO UPDATE SET path = excluded.path
                 RETURNING path, id, added_at",
                params![path, Uuid::now_v7(), self.0.now],
                ProjectInfo::from_row,
            )
            .map_err(Into::into)
    }

    /// Adds a copy of a project from another node, under that project's id.
    pub fn add_copy(&self, path: &str, id: Uuid) -> Result<ProjectInfo, StoreError> {
        self.0
            .conn
            .query_row(
                "INSERT INTO projects (path, id, added_at) VALUES (?1, ?2, ?3)
                 RETURNING path, id, added_at",
                params![path, id, self.0.now],
                ProjectInfo::from_row,
            )
            .map_err(Into::into)
    }

    /// The HEAD commit and working tree a sync last wrote into a project's copy here.
    pub fn last_write(&self, id: Uuid) -> Result<Option<(String, String)>, StoreError> {
        self.0
            .conn
            .query_row(
                "SELECT head, tree FROM project_writes WHERE project = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_last_write(&self, id: Uuid, head: &str, tree: &str) -> Result<(), StoreError> {
        self.0.conn.execute(
            "INSERT INTO project_writes (project, head, tree) VALUES (?1, ?2, ?3)
             ON CONFLICT (project) DO UPDATE SET head = excluded.head, tree = excluded.tree",
            params![id, head, tree],
        )?;

        Ok(())
    }

    /// Removes (stops trusting) a project.
    pub fn remove(&self, path: &str) -> Result<ProjectInfo, StoreError> {
        self.0
            .conn
            .query_row(
                "DELETE FROM projects WHERE path = ?1 RETURNING path, id, added_at",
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
            id: row.get("id")?,
            added_at: row.get("added_at")?,
        })
    }
}
