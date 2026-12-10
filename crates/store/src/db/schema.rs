//! The schema, as a list of migrations tracked with SQLite's `user_version`.

use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};

use crate::StoreError;

/// Migrations in order; `MIGRATIONS[n]` takes the schema from version `n` to `n + 1`.
///
/// Until hame's first release, a schema change edits migration 1 and existing databases are
/// deleted. From then on migrations are append-only: one that has shipped is never edited,
/// and every change is a new migration.
const MIGRATIONS: &[M<'static>] = &[
    // 1: sessions with their event logs, inboxes and task lists (a deleted task keeps its
    // row with no task, so its id isn't reused); providers (secrets live in the keychain
    // or a private file) and the model lists their APIs last reported; trusted projects, by canonical path; "don't ask again" grants for a session,
    // project or workspace (keyed by the session id or the folder); and every attachment an
    // event refers to, so attachment files nothing refers to can be swept; and commands the
    // supervisor runs for sessions, until their end is handled; and the device list's
    // signed operations, in the order they were accepted, which puts parents first; and the
    // last addresses each of your other nodes was reached at; and each node's newest signed
    // snapshot for the session directory; and what a project sync last wrote into each
    // copy here, so a copy changed since can be told apart.
    M::up(
        r"
    CREATE TABLE sessions (
        id          BLOB PRIMARY KEY,
        title       TEXT,
        working_dir TEXT    NOT NULL,
        current_dir TEXT    NOT NULL,
        created_at  INTEGER NOT NULL,
        archived_at INTEGER,
        last_seq    INTEGER NOT NULL,
        state       TEXT    NOT NULL DEFAULT 'idle',
        model       TEXT,
        reasoning   TEXT,
        mode        TEXT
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

    CREATE TABLE inbox (
        id       BLOB PRIMARY KEY,
        session  BLOB    NOT NULL REFERENCES sessions(id),
        position INTEGER NOT NULL,
        text     TEXT    NOT NULL,
        -- JSON array of attachments.
        attachments TEXT NOT NULL,
        mode     TEXT    NOT NULL,
        kind     TEXT    NOT NULL
    ) STRICT;

    CREATE INDEX inbox_by_session ON inbox (session, position);

    CREATE TABLE tasks (
        session BLOB    NOT NULL REFERENCES sessions(id),
        id      INTEGER NOT NULL,
        task    TEXT,
        PRIMARY KEY (session, id)
    ) STRICT;

    CREATE TABLE providers (
        name              TEXT PRIMARY KEY,
        type              TEXT    NOT NULL,
        url               TEXT,
        hint              TEXT,
        added_at          INTEGER NOT NULL,
        models_fetched_at INTEGER
    ) STRICT;

    CREATE TABLE models (
        provider          TEXT    NOT NULL REFERENCES providers(name) ON DELETE CASCADE,
        id                TEXT    NOT NULL,
        display_name      TEXT    NOT NULL,
        context_window    INTEGER,
        max_output_tokens INTEGER,
        reasoning_levels  TEXT    NOT NULL,
        PRIMARY KEY (provider, id)
    ) STRICT;

    CREATE TABLE projects (
        path     TEXT PRIMARY KEY,
        id       BLOB    NOT NULL UNIQUE,
        added_at INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE grants (
        id         INTEGER PRIMARY KEY,
        scope      TEXT    NOT NULL,
        key        TEXT    NOT NULL,
        rule       TEXT    NOT NULL,
        created_at INTEGER NOT NULL,
        UNIQUE (scope, key, rule)
    ) STRICT;

    CREATE TABLE attachments (
        hash TEXT PRIMARY KEY
    ) STRICT;

    CREATE TABLE commands (
        id         TEXT PRIMARY KEY,
        session    BLOB    NOT NULL REFERENCES sessions(id),
        background INTEGER NOT NULL,
        by_user    INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE device_ops (
        seq       INTEGER PRIMARY KEY,
        id        BLOB    NOT NULL UNIQUE,
        operation BLOB    NOT NULL
    ) STRICT;

    CREATE TABLE node_addresses (
        key   BLOB PRIMARY KEY,
        addrs TEXT NOT NULL
    ) STRICT;

    CREATE TABLE node_snapshots (
        key      BLOB PRIMARY KEY,
        snapshot BLOB NOT NULL
    ) STRICT;

    CREATE TABLE project_writes (
        project BLOB PRIMARY KEY,
        head    TEXT NOT NULL,
        tree    TEXT NOT NULL
    ) STRICT;
    ",
    ),
];

/// The schema version this build writes.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

/// Brings the database up to [`SCHEMA_VERSION`]. Safe to run on every start.
pub(super) fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    Migrations::from_slice(MIGRATIONS).to_latest(conn)?;

    Ok(())
}
