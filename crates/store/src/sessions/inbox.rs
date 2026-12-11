//! Each session's inbox: messages waiting to be delivered into the conversation. Items can
//! change only while waiting, and delivery takes an item's current text in the same
//! transaction that removes it.

use hame_proto::control::session::{
    InboxItem, InputId, InputKind, InputMode, Seq, SessionEvent, SessionId,
};
use rusqlite::{OptionalExtension, Row, params};

use super::Written;
use crate::StoreError;
use crate::db::sql::{FromRow, Named};
use crate::store::Tx;

/// Sessions' inboxes.
#[derive(Debug)]
pub struct Inbox<'t>(pub(crate) &'t Tx<'t>);

impl Inbox<'_> {
    /// The messages waiting in a session's inbox, oldest first.
    pub fn waiting(&self, session: SessionId) -> Result<Vec<InboxItem>, StoreError> {
        let mut stmt = self.0.conn.prepare_cached(
            "SELECT id, text, attachments, mode, kind FROM inbox WHERE session = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map([session], InboxItem::from_row)?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Delivers a waiting item into the conversation (`input.delivered`, with its current
    /// text and mode). Fails with [`StoreError::InputNotWaiting`] if it was cancelled or
    /// delivered meanwhile.
    pub fn deliver(&self, session: SessionId, item: InputId) -> Result<Written, StoreError> {
        let sessions = self.0.sessions();
        let info = sessions
            .get(session)?
            .ok_or(StoreError::NotFound(session))?;
        let waiting = self.still_waiting(session, item)?;
        let event = SessionEvent::InputDelivered {
            id: item,
            text: waiting.text,
            attachments: waiting.attachments,
            mode: waiting.mode,
            kind: waiting.kind,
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
        let conn = self.0.conn;
        match event {
            SessionEvent::InputAdded { item } => {
                conn.execute(
                    "INSERT INTO inbox (id, session, position, text, attachments, mode, kind)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        item.id,
                        session,
                        seq,
                        item.text,
                        serde_json::to_string(&item.attachments).expect("attachments serialize"),
                        Named(item.mode),
                        Named(item.kind)
                    ],
                )?;
            }
            SessionEvent::InputEdited { id, text } => {
                self.changeable(session, *id)?;
                conn.execute(
                    "UPDATE inbox SET text = ?2 WHERE id = ?1",
                    params![id, text],
                )?;
            }
            SessionEvent::InputModeChanged { id, mode } => {
                self.changeable(session, *id)?;
                conn.execute(
                    "UPDATE inbox SET mode = ?2 WHERE id = ?1",
                    params![id, Named(*mode)],
                )?;
            }
            SessionEvent::InputCancelled { id } | SessionEvent::InputDelivered { id, .. } => {
                self.still_waiting(session, *id)?;
                conn.execute("DELETE FROM inbox WHERE id = ?1", [id])?;
            }
            _ => {}
        }

        Ok(())
    }

    /// Fails unless the item is a message still waiting in this session: notices and
    /// compaction requests can't be changed.
    fn changeable(&self, session: SessionId, id: InputId) -> Result<(), StoreError> {
        match self.still_waiting(session, id)?.kind {
            InputKind::Message => Ok(()),
            InputKind::Notice | InputKind::Compact => Err(StoreError::NotChangeable(id)),
        }
    }

    /// The item, if it's still waiting in this session.
    fn still_waiting(&self, session: SessionId, id: InputId) -> Result<InboxItem, StoreError> {
        self.0
            .conn
            .prepare_cached(
                "SELECT id, text, attachments, mode, kind FROM inbox WHERE id = ?1 AND session = ?2",
            )?
            .query_row([id, session], InboxItem::from_row)
            .optional()?
            .ok_or(StoreError::InputNotWaiting(id))
    }
}

impl FromRow for InboxItem {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(InboxItem {
            id: row.get("id")?,
            text: row.get("text")?,
            attachments: serde_json::from_str(&row.get::<_, String>("attachments")?).map_err(
                |e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                },
            )?,
            mode: row.get::<_, Named<InputMode>>("mode")?.0,
            kind: row.get::<_, Named<InputKind>>("kind")?.0,
        })
    }
}
