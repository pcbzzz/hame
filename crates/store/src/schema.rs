//! Database schema and migrations, tracked with SQLite's `user_version`.

use rusqlite::Connection;

use crate::StoreError;

/// Migrations in order; `MIGRATIONS[n]` takes the schema from version `n` to `n + 1`.
/// Never edit a migration that has shipped; add a new one.
const MIGRATIONS: &[&str] = &[
    // 1: sessions and their events.
    r"
    CREATE TABLE sessions (
        id          BLOB PRIMARY KEY,
        title       TEXT,
        working_dir TEXT,
        created_at  INTEGER NOT NULL,
        archived_at INTEGER,
        last_seq    INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE events (
        pos     INTEGER PRIMARY KEY,
        session BLOB    NOT NULL REFERENCES sessions(id),
        seq     INTEGER NOT NULL,
        id      BLOB    NOT NULL UNIQUE,
        type    TEXT    NOT NULL,
        version INTEGER NOT NULL,
        ts      INTEGER NOT NULL,
        payload TEXT    NOT NULL,
        UNIQUE (session, seq)
    ) STRICT;
    ",
    // 2: provider credentials (metadata only; secrets live in the keychain or a private
    // file), and every id ever issued, so ids are never reused.
    r"
    CREATE TABLE credentials (
        id         TEXT PRIMARY KEY,
        provider   TEXT    NOT NULL,
        label      TEXT,
        hint       TEXT    NOT NULL,
        created_at INTEGER NOT NULL,
        is_default INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE credential_ids (
        id TEXT PRIMARY KEY
    ) STRICT;
    ",
    // 3: trusted projects, by canonical path. Adding a project is trusting it.
    r"
    CREATE TABLE projects (
        path     TEXT PRIMARY KEY,
        added_at INTEGER NOT NULL
    ) STRICT;
    ",
    // 4: the agent loop: each session's state (idle, running, error), and the messages
    // waiting in its inbox, in the order they were added.
    r"
    ALTER TABLE sessions ADD COLUMN state TEXT NOT NULL DEFAULT 'idle';

    CREATE TABLE inbox (
        id       BLOB PRIMARY KEY,
        session  BLOB    NOT NULL REFERENCES sessions(id),
        position INTEGER NOT NULL,
        text     TEXT    NOT NULL,
        mode     TEXT    NOT NULL
    ) STRICT;

    CREATE INDEX inbox_by_session ON inbox (session, position);
    ",
    // 5: "don't ask again" grants from permission prompts: allow rules for a session,
    // project or workspace (the key is the session id or the folder).
    r"
    CREATE TABLE grants (
        id         INTEGER PRIMARY KEY,
        scope      TEXT    NOT NULL,
        key        TEXT    NOT NULL,
        rule       TEXT    NOT NULL,
        created_at INTEGER NOT NULL,
        UNIQUE (scope, key, rule)
    ) STRICT;
    ",
    // 6: every session has a working folder. SQLite can't add NOT NULL to a column, so the
    // table is rebuilt.
    r"
    CREATE TABLE sessions_new (
        id          BLOB PRIMARY KEY,
        title       TEXT,
        working_dir TEXT    NOT NULL,
        created_at  INTEGER NOT NULL,
        archived_at INTEGER,
        last_seq    INTEGER NOT NULL,
        state       TEXT    NOT NULL DEFAULT 'idle'
    ) STRICT;

    INSERT INTO sessions_new (id, title, working_dir, created_at, archived_at, last_seq, state)
        SELECT id, title, working_dir, created_at, archived_at, last_seq, state FROM sessions;

    DROP TABLE sessions;
    ALTER TABLE sessions_new RENAME TO sessions;
    ",
];

/// The schema version this build writes.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

/// Settings for the single writing connection.
pub(crate) fn configure_writer(conn: &Connection) -> Result<(), StoreError> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;

    Ok(())
}

/// Settings for read-only connections.
pub(crate) fn configure_reader(conn: &Connection) -> Result<(), StoreError> {
    conn.pragma_update(None, "query_only", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;

    Ok(())
}

/// Brings the database up to [`SCHEMA_VERSION`]. Safe to run on every start.
///
/// Foreign keys are off while migrations run, since rebuilding a table that others refer
/// to (SQLite's way to change a column) would otherwise break them midway; afterwards
/// every reference is checked.
pub(crate) fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let current: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if current > SCHEMA_VERSION {
        return Err(StoreError::NewerSchema {
            found: current,
            supported: SCHEMA_VERSION,
        });
    }

    conn.pragma_update(None, "foreign_keys", "OFF")?;
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let target = index as u32 + 1;
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", target)?;
        tx.commit()?;
        tracing::info!(version = target, "applied database migration");
    }
    let broken: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
        [],
        |row| row.get(0),
    )?;
    if broken {
        return Err(StoreError::Corrupt(
            "a migration broke a reference between tables".into(),
        ));
    }
    conn.pragma_update(None, "foreign_keys", "ON")?;

    Ok(())
}
