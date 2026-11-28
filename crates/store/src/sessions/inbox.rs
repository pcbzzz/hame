//! Each session's inbox: messages waiting to be delivered into the conversation. Items can
//! change only while waiting, and delivery takes an item's current text in the same
//! transaction that removes it.

use hame_proto::control::session::{InboxItem, InputId, InputMode, Seq, SessionEvent, SessionId};
use rusqlite::{Row, params};

use super::Written;
use crate::StoreError;
use crate::db::sql::{FromRow, Named};
use crate::store::{Read, Write};

impl FromRow for InboxItem {
    const TABLE: &str = "inbox";
    const COLUMNS: &str = "id, text, mode";

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(InboxItem {
            id: row.get("id")?,
            text: row.get("text")?,
            mode: row.get::<_, Named<InputMode>>("mode")?.0,
        })
    }
}

impl Read<'_> {
    /// The messages waiting in a session's inbox, oldest first.
    pub fn inbox(&self, session: SessionId) -> Result<Vec<InboxItem>, StoreError> {
        self.all("WHERE session = ?1 ORDER BY position", [session])
    }

    /// The inbox item, if it's still waiting in this session.
    fn waiting(&self, session: SessionId, item: InputId) -> Result<InboxItem, StoreError> {
        self.one("WHERE id = ?1 AND session = ?2", [item, session])?
            .ok_or(StoreError::InputNotWaiting(item))
    }
}

impl Write<'_> {
    /// Delivers a waiting inbox item into the conversation (`input.delivered`, with its
    /// current text and mode). Fails with [`StoreError::InputNotWaiting`] if it was
    /// cancelled or delivered meanwhile.
    pub fn deliver(&mut self, session: SessionId, item: InputId) -> Result<Written, StoreError> {
        let info = self
            .session(session)?
            .ok_or(StoreError::NotFound(session))?;
        let waiting = self.waiting(session, item)?;
        self.conn
            .execute("DELETE FROM inbox WHERE id = ?1", [item])?;
        let event = SessionEvent::InputDelivered {
            id: item,
            text: waiting.text,
            mode: waiting.mode,
        };

        self.record(session, info.last_seq + 1, event)
    }

    /// Adds an item at `position` (the `seq` of the event that added it).
    pub(crate) fn add_input(
        &self,
        session: SessionId,
        position: Seq,
        item: &InboxItem,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO inbox (id, session, position, text, mode) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![item.id, session, position, item.text, Named(item.mode)],
        )?;

        Ok(())
    }

    pub(crate) fn edit_input(
        &self,
        session: SessionId,
        item: InputId,
        text: &str,
    ) -> Result<(), StoreError> {
        self.waiting(session, item)?;
        self.conn.execute(
            "UPDATE inbox SET text = ?2 WHERE id = ?1",
            params![item, text],
        )?;

        Ok(())
    }

    pub(crate) fn set_input_mode(
        &self,
        session: SessionId,
        item: InputId,
        mode: InputMode,
    ) -> Result<(), StoreError> {
        self.waiting(session, item)?;
        self.conn.execute(
            "UPDATE inbox SET mode = ?2 WHERE id = ?1",
            params![item, Named(mode)],
        )?;

        Ok(())
    }

    pub(crate) fn cancel_input(&self, session: SessionId, item: InputId) -> Result<(), StoreError> {
        self.waiting(session, item)?;
        self.conn
            .execute("DELETE FROM inbox WHERE id = ?1", [item])?;

        Ok(())
    }
}
