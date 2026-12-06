//! Each session's task list, kept from `task.changed` and `task.deleted` events.

use hame_proto::control::session::{SessionEvent, SessionId, Task, TaskId};
use rusqlite::{OptionalExtension, params};

use crate::StoreError;
use crate::store::Tx;

/// Sessions' task lists.
#[derive(Debug)]
pub struct TaskLists<'t>(pub(crate) &'t Tx<'t>);

impl TaskLists<'_> {
    /// A session's tasks, in order of creation.
    pub fn list(&self, session: SessionId) -> Result<Vec<Task>, StoreError> {
        let mut stmt = self.0.conn.prepare_cached(
            "SELECT task FROM tasks WHERE session = ?1 AND task IS NOT NULL ORDER BY id",
        )?;
        let rows = stmt.query_map([session], |row| row.get::<_, String>(0))?;

        rows.map(|json| read(&json?)).collect()
    }

    /// The id the session's next task gets: deleted tasks' ids aren't reused.
    pub fn next_id(&self, session: SessionId) -> Result<TaskId, StoreError> {
        let last: i64 = self.0.conn.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM tasks WHERE session = ?1",
            [session],
            |row| row.get(0),
        )?;

        Ok((last + 1).to_string())
    }

    /// One task, unless it doesn't exist or was deleted.
    pub fn get(&self, session: SessionId, id: &str) -> Result<Option<Task>, StoreError> {
        let Ok(number) = id.parse::<i64>() else {
            return Ok(None);
        };
        let json: Option<Option<String>> = self
            .0
            .conn
            .query_row(
                "SELECT task FROM tasks WHERE session = ?1 AND id = ?2",
                params![session, number],
                |row| row.get(0),
            )
            .optional()?;

        json.flatten().map(|json| read(&json)).transpose()
    }

    /// How an event changes the task list; events it doesn't mention leave it alone.
    pub(super) fn project(
        &self,
        session: SessionId,
        event: &SessionEvent,
    ) -> Result<(), StoreError> {
        let number = |id: &str| {
            id.parse::<i64>()
                .map_err(|_| StoreError::InvalidEvent(format!("task id `{id}` isn't a number")))
        };
        match event {
            SessionEvent::TaskChanged { task } => {
                self.0.conn.execute(
                    "INSERT OR REPLACE INTO tasks (session, id, task) VALUES (?1, ?2, ?3)",
                    params![
                        session,
                        number(&task.id)?,
                        serde_json::to_string(task).expect("tasks serialize")
                    ],
                )?;
            }
            SessionEvent::TaskDeleted { id } => {
                self.0.conn.execute(
                    "UPDATE tasks SET task = NULL WHERE session = ?1 AND id = ?2",
                    params![session, number(id)?],
                )?;
            }
            _ => {}
        }

        Ok(())
    }
}

/// A stored task.
fn read(json: &str) -> Result<Task, StoreError> {
    serde_json::from_str(json).map_err(|e| StoreError::Corrupt(format!("a stored task: {e}")))
}
