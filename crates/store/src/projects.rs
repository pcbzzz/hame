//! Trusted projects: adding a project is trusting it (D57). Stored here, in the daemon,
//! never in the repo.

use harness_proto::control::config::ProjectInfo;
use rusqlite::{Connection, OptionalExtension, Row, params};
use tokio::sync::oneshot;

use crate::writer::Writer;
use crate::{StoreError, now_ms};

pub(crate) type Reply = oneshot::Sender<Result<ProjectInfo, StoreError>>;

#[derive(Debug)]
pub(crate) enum Command {
    /// Adds (trusts) a project; adding one that's already there returns it unchanged.
    Add {
        path: String,
        reply: Reply,
    },
    Remove {
        path: String,
        reply: Reply,
    },
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<ProjectInfo> {
    Ok(ProjectInfo {
        path: row.get(0)?,
        added_at: row.get(1)?,
    })
}

fn load(conn: &Connection, path: &str) -> Result<Option<ProjectInfo>, StoreError> {
    conn.query_row(
        "SELECT path, added_at FROM projects WHERE path = ?1",
        params![path],
        from_row,
    )
    .optional()
    .map_err(Into::into)
}

impl Writer {
    /// Applies one project command and sends its reply.
    pub(crate) fn project(&mut self, command: Command) {
        match command {
            Command::Add { path, reply } => {
                let _ = reply.send(self.add_project(&path));
            }
            Command::Remove { path, reply } => {
                let _ = reply.send(self.remove_project(&path));
            }
        }
    }

    fn add_project(&mut self, path: &str) -> Result<ProjectInfo, StoreError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO projects (path, added_at) VALUES (?1, ?2)",
            params![path, now_ms()],
        )?;
        let info = load(&tx, path)?.ok_or_else(|| StoreError::ProjectNotFound(path.to_string()))?;
        tx.commit()?;

        Ok(info)
    }

    fn remove_project(&mut self, path: &str) -> Result<ProjectInfo, StoreError> {
        let tx = self.conn.transaction()?;
        let info = load(&tx, path)?.ok_or_else(|| StoreError::ProjectNotFound(path.to_string()))?;
        tx.execute("DELETE FROM projects WHERE path = ?1", params![path])?;
        tx.commit()?;

        Ok(info)
    }
}

pub(crate) fn list(conn: &Connection) -> Result<Vec<ProjectInfo>, StoreError> {
    let mut stmt = conn.prepare_cached("SELECT path, added_at FROM projects ORDER BY path")?;
    let rows = stmt.query_map([], from_row)?;
    rows.collect::<Result<_, _>>().map_err(Into::into)
}
