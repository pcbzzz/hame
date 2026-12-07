//! Commands the supervisor is running for sessions, by id (the tool call's id), so exits
//! reach the right session even after a restart, and a background command's exit becomes a
//! notice rather than a tool result.

use hame_proto::control::session::SessionId;
use rusqlite::{OptionalExtension, Row, params};

use crate::StoreError;
use crate::db::sql::FromRow;
use crate::store::Tx;

/// A command a session started that hasn't been handled since it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub id: String,
    pub session: SessionId,
    /// Whether its call already returned; its exit is then told as a notice.
    pub background: bool,
    /// A person's `!` command rather than a tool call's.
    pub by_user: bool,
}

/// Sessions' running commands.
#[derive(Debug)]
pub struct Commands<'t>(pub(crate) &'t Tx<'t>);

impl Commands<'_> {
    /// Records a command before it starts.
    pub fn add(&self, command: &Command) -> Result<(), StoreError> {
        self.0.conn.execute(
            "INSERT INTO commands (id, session, background, by_user) VALUES (?1, ?2, ?3, ?4)",
            params![
                command.id,
                command.session,
                command.background,
                command.by_user
            ],
        )?;

        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<Option<Command>, StoreError> {
        self.0
            .conn
            .prepare_cached("SELECT id, session, background, by_user FROM commands WHERE id = ?1")?
            .query_row([id], Command::from_row)
            .optional()
            .map_err(Into::into)
    }

    /// Whether any command is waiting to have its end handled.
    pub fn any(&self) -> Result<bool, StoreError> {
        self.0
            .conn
            .query_row("SELECT EXISTS (SELECT 1 FROM commands)", [], |row| {
                row.get(0)
            })
            .map_err(Into::into)
    }

    /// A session's tool calls' commands whose calls are still waiting on them.
    pub fn foreground(&self, session: SessionId) -> Result<Vec<Command>, StoreError> {
        let mut stmt = self.0.conn.prepare_cached(
            "SELECT id, session, background, by_user FROM commands
             WHERE session = ?1 AND background = 0 AND by_user = 0 ORDER BY id",
        )?;
        let rows = stmt.query_map([session], Command::from_row)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Every session's `!` commands.
    pub fn by_user(&self) -> Result<Vec<Command>, StoreError> {
        let mut stmt = self.0.conn.prepare_cached(
            "SELECT id, session, background, by_user FROM commands WHERE by_user = 1 ORDER BY id",
        )?;
        let rows = stmt.query_map([], Command::from_row)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Moves a command to the background: its call returns, and its exit becomes a notice.
    pub fn set_background(&self, id: &str) -> Result<(), StoreError> {
        self.0
            .conn
            .execute("UPDATE commands SET background = 1 WHERE id = ?1", [id])?;

        Ok(())
    }

    /// Forgets a command once its end has been handled. Returns it if it was known.
    pub fn remove(&self, id: &str) -> Result<Option<Command>, StoreError> {
        self.0
            .conn
            .query_row(
                "DELETE FROM commands WHERE id = ?1 RETURNING id, session, background, by_user",
                [id],
                Command::from_row,
            )
            .optional()
            .map_err(Into::into)
    }
}

impl FromRow for Command {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Command {
            id: row.get("id")?,
            session: row.get("session")?,
            background: row.get("background")?,
            by_user: row.get("by_user")?,
        })
    }
}
