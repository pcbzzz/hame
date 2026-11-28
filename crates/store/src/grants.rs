//! "Don't ask again" grants from permission prompts: allow rules for a session, project or
//! workspace.

use hame_proto::control::session::{GrantScope, SessionId};
use rusqlite::{Row, params, params_from_iter};

use crate::StoreError;
use crate::db::sql::{FromRow, Named};
use crate::store::sealed::Tx;
use crate::store::{View, Write};

/// A stored "don't ask again" grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub scope: GrantScope,
    /// The session id, or the project or workspace folder.
    pub key: String,
    pub rule: String,
}

impl FromRow for Grant {
    const TABLE: &str = "grants";
    const COLUMNS: &str = "scope, key, rule";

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
pub struct Grants<'t, V>(pub(crate) &'t V);

impl<V: View> Grants<'_, V> {
    /// The grants that apply: those for this session, and for any of `folders` (its
    /// project and workspace), oldest first.
    pub fn applying(
        &self,
        session: SessionId,
        folders: &[String],
    ) -> Result<Vec<Grant>, StoreError> {
        let placeholders = vec!["?"; folders.len()].join(", ");
        let session = session.to_string();

        self.0.all(
            &format!(
                "WHERE (scope = 'session' AND key = ?1)
                    OR (scope IN ('project', 'workspace') AND key IN ({placeholders}))
                 ORDER BY id"
            ),
            params_from_iter(std::iter::once(&session).chain(folders)),
        )
    }
}

impl Grants<'_, Write<'_>> {
    /// Stores grants; ones already stored are left as they are.
    pub fn add(&self, grants: &[Grant]) -> Result<(), StoreError> {
        for grant in grants {
            self.0.conn().execute(
                "INSERT OR IGNORE INTO grants (scope, key, rule, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![Named(grant.scope), grant.key, grant.rule, self.0.now],
            )?;
        }

        Ok(())
    }
}
