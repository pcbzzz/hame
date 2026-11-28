//! "Don't ask again" grants from permission prompts: allow rules for a session, project or
//! workspace.

use hame_proto::control::session::{GrantScope, SessionId};
use rusqlite::{Row, params, params_from_iter};

use crate::StoreError;
use crate::db::sql::{FromRow, Named};
use crate::store::Tx;

/// A stored "don't ask again" grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub scope: GrantScope,
    /// The session id, or the project or workspace folder.
    pub key: String,
    pub rule: String,
}

impl FromRow for Grant {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Grant {
            scope: row.get::<_, Named<GrantScope>>("scope")?.0,
            key: row.get("key")?,
            rule: row.get("rule")?,
        })
    }
}

/// "Don't ask again" grants.
#[derive(Debug)]
pub struct Grants<'t>(pub(crate) &'t Tx<'t>);

impl Grants<'_> {
    /// The grants that apply: those for this session, and for any of `folders` (its
    /// project and workspace), oldest first.
    pub fn applying(
        &self,
        session: SessionId,
        folders: &[String],
    ) -> Result<Vec<Grant>, StoreError> {
        let placeholders = vec!["?"; folders.len()].join(", ");
        let session = session.to_string();
        let mut stmt = self.0.conn.prepare(&format!(
            "SELECT scope, key, rule FROM grants
             WHERE (scope = 'session' AND key = ?1)
                OR (scope IN ('project', 'workspace') AND key IN ({placeholders}))
             ORDER BY id"
        ))?;

        let rows = stmt.query_map(
            params_from_iter(std::iter::once(&session).chain(folders)),
            Grant::from_row,
        )?;

        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Stores grants; ones already stored are left as they are.
    pub fn add(&self, grants: &[Grant]) -> Result<(), StoreError> {
        for grant in grants {
            self.0.conn.execute(
                "INSERT OR IGNORE INTO grants (scope, key, rule, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![Named(grant.scope), grant.key, grant.rule, self.0.now],
            )?;
        }

        Ok(())
    }
}
