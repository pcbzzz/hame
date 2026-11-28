//! Each session's inbox: messages waiting to be delivered into the conversation. Items can
//! change only while waiting, and delivery takes an item's current text in the same
//! transaction that removes it.

use hame_proto::control::session::{InboxItem, InputId, InputMode, Seq, SessionEvent, SessionId};
use rusqlite::{Row, params};

use super::Written;
use crate::StoreError;
use crate::db::sql::{FromRow, Named};
use crate::store::sealed::Tx;
use crate::store::{View, Write};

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

/// Sessions' inboxes.
#[derive(Debug)]
pub struct Inbox<'t, V>(pub(crate) &'t V);

impl<V: View> Inbox<'_, V> {
    /// The messages waiting in a session's inbox, oldest first.
    pub fn waiting(&self, session: SessionId) -> Result<Vec<InboxItem>, StoreError> {
        self.0
            .all("WHERE session = ?1 ORDER BY position", [session])
    }

    /// The item, if it's still waiting in this session.
    fn item(&self, session: SessionId, item: InputId) -> Result<InboxItem, StoreError> {
        self.0
            .one("WHERE id = ?1 AND session = ?2", [item, session])?
            .ok_or(StoreError::InputNotWaiting(item))
    }
}

impl Inbox<'_, Write<'_>> {
    /// Delivers a waiting item into the conversation (`input.delivered`, with its current
    /// text and mode). Fails with [`StoreError::InputNotWaiting`] if it was cancelled or
    /// delivered meanwhile.
    pub fn deliver(&self, session: SessionId, item: InputId) -> Result<Written, StoreError> {
        let sessions = self.0.sessions();
        let info = sessions
            .get(session)?
            .ok_or(StoreError::NotFound(session))?;
        let waiting = self.item(session, item)?;
        let event = SessionEvent::InputDelivered {
            id: item,
            text: waiting.text,
            mode: waiting.mode,
        };

        sessions.commit(info, event)
    }

    /// How an event changes the inbox; events it doesn't mention leave it alone. Items are
    /// ordered by the `seq` of the event that added them.
    pub(super) fn project(
        &self,
        session: SessionId,
        seq: Seq,
        event: &SessionEvent,
    ) -> Result<(), StoreError> {
        let conn = self.0.conn();
        match event {
            SessionEvent::InputAdded { item } => {
                conn.execute(
                    "INSERT INTO inbox (id, session, position, text, mode)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![item.id, session, seq, item.text, Named(item.mode)],
                )?;
            }
            SessionEvent::InputEdited { id, text } => {
                self.item(session, *id)?;
                conn.execute(
                    "UPDATE inbox SET text = ?2 WHERE id = ?1",
                    params![id, text],
                )?;
            }
            SessionEvent::InputModeChanged { id, mode } => {
                self.item(session, *id)?;
                conn.execute(
                    "UPDATE inbox SET mode = ?2 WHERE id = ?1",
                    params![id, Named(*mode)],
                )?;
            }
            SessionEvent::InputCancelled { id } | SessionEvent::InputDelivered { id, .. } => {
                self.item(session, *id)?;
                conn.execute("DELETE FROM inbox WHERE id = ?1", [id])?;
            }
            _ => {}
        }

        Ok(())
    }
}
