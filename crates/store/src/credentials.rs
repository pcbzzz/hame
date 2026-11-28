//! Credential metadata: id, provider, label, a hint of the secret, and which one is the
//! default per provider. Secrets themselves are never stored here (the daemon keeps them
//! in the OS keychain or a private file).

use harness_proto::control::credential::{CredentialId, CredentialInfo};
use rusqlite::{Connection, OptionalExtension, Row, params};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::writer::Writer;
use crate::{StoreError, now_ms};

pub(crate) type Reply = oneshot::Sender<Result<CredentialInfo, StoreError>>;

#[derive(Debug)]
pub(crate) enum Command {
    Add {
        provider: String,
        label: Option<String>,
        hint: String,
        reply: Reply,
    },
    Remove {
        id: CredentialId,
        reply: Reply,
    },
    SetDefault {
        id: CredentialId,
        reply: Reply,
    },
}

const COLUMNS: &str = "id, provider, label, hint, created_at, is_default";

fn from_row(row: &Row<'_>) -> rusqlite::Result<CredentialInfo> {
    Ok(CredentialInfo {
        id: row.get(0)?,
        provider: row.get(1)?,
        label: row.get(2)?,
        hint: row.get(3)?,
        created_at: row.get(4)?,
        is_default: row.get::<_, i64>(5)? != 0,
    })
}

fn load(conn: &Connection, id: &str) -> Result<Option<CredentialInfo>, StoreError> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM credentials WHERE id = ?1"),
        params![id],
        from_row,
    )
    .optional()
    .map_err(Into::into)
}

/// A new id like `anthropic-3fa2c1`, from the random end of a UUIDv7.
fn new_id(provider: &str) -> CredentialId {
    let random = Uuid::now_v7().simple().to_string();
    format!("{provider}-{}", &random[random.len() - 6..])
}

impl Writer {
    /// Applies one credential command and sends its reply.
    pub(crate) fn credential(&mut self, command: Command) {
        match command {
            Command::Add {
                provider,
                label,
                hint,
                reply,
            } => {
                let _ = reply.send(self.add_credential(&provider, label, &hint));
            }
            Command::Remove { id, reply } => {
                let _ = reply.send(self.remove_credential(&id));
            }
            Command::SetDefault { id, reply } => {
                let _ = reply.send(self.set_default_credential(&id));
            }
        }
    }

    fn add_credential(
        &mut self,
        provider: &str,
        label: Option<String>,
        hint: &str,
    ) -> Result<CredentialInfo, StoreError> {
        let tx = self.conn.transaction()?;
        let has_default: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM credentials WHERE provider = ?1 AND is_default = 1)",
            params![provider],
            |row| row.get(0),
        )?;
        // Ids are never reused; retry the (unlikely) collision with a past id.
        let mut id = new_id(provider);
        for _ in 0..8 {
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM credential_ids WHERE id = ?1)",
                params![id],
                |row| row.get(0),
            )?;
            if !taken {
                break;
            }
            id = new_id(provider);
        }
        tx.execute("INSERT INTO credential_ids (id) VALUES (?1)", params![id])?;
        tx.execute(
            "INSERT INTO credentials (id, provider, label, hint, created_at, is_default)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, provider, label, hint, now_ms(), !has_default],
        )?;
        let info = load(&tx, &id)?.ok_or_else(|| StoreError::CredentialNotFound(id.clone()))?;
        tx.commit()?;

        Ok(info)
    }

    /// Removes a credential. If it was the default, the provider's newest remaining
    /// credential becomes the default. Returns the removed credential.
    fn remove_credential(&mut self, id: &str) -> Result<CredentialInfo, StoreError> {
        let tx = self.conn.transaction()?;
        let info = load(&tx, id)?.ok_or_else(|| StoreError::CredentialNotFound(id.to_string()))?;
        tx.execute("DELETE FROM credentials WHERE id = ?1", params![id])?;
        if info.is_default {
            tx.execute(
                "UPDATE credentials SET is_default = 1 WHERE id = (
                     SELECT id FROM credentials WHERE provider = ?1
                     ORDER BY rowid DESC LIMIT 1)",
                params![info.provider],
            )?;
        }
        tx.commit()?;

        Ok(info)
    }

    fn set_default_credential(&mut self, id: &str) -> Result<CredentialInfo, StoreError> {
        let tx = self.conn.transaction()?;
        let info = load(&tx, id)?.ok_or_else(|| StoreError::CredentialNotFound(id.to_string()))?;
        tx.execute(
            "UPDATE credentials SET is_default = (id = ?1) WHERE provider = ?2",
            params![id, info.provider],
        )?;
        let info = load(&tx, id)?.ok_or_else(|| StoreError::CredentialNotFound(id.to_string()))?;
        tx.commit()?;

        Ok(info)
    }
}

/// Every credential, grouped by provider, newest first. "Newest" is insertion order
/// (rowid), not `created_at`: several can be added within one millisecond.
pub(crate) fn list(conn: &Connection) -> Result<Vec<CredentialInfo>, StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM credentials ORDER BY provider, rowid DESC"
    ))?;
    let rows = stmt.query_map([], from_row)?;
    rows.collect::<Result<_, _>>().map_err(Into::into)
}

pub(crate) fn get(conn: &Connection, id: &str) -> Result<Option<CredentialInfo>, StoreError> {
    load(conn, id)
}
