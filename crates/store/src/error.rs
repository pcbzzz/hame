use std::path::PathBuf;

use hame_proto::control::session::{EventDecodeError, InputId, SessionId};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use rusqlite_migration::MigrationDefinitionError;

use crate::SCHEMA_VERSION;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("session {0} not found")]
    NotFound(SessionId),
    #[error("no provider named `{0}`")]
    ProviderNotFound(String),
    #[error("a provider named `{0}` already exists")]
    ProviderExists(String),
    #[error("project {0} isn't added")]
    ProjectNotFound(String),
    /// The inbox item was already delivered or cancelled (or never existed).
    #[error("message {0} is no longer waiting")]
    InputNotWaiting(InputId),
    /// The inbox item is a notice from the daemon, which can't be edited or switched.
    #[error("{0} is a notice; it can be cancelled but not changed")]
    NotChangeable(InputId),
    #[error("invalid event: {0}")]
    InvalidEvent(String),
    #[error(
        "the database was written by a newer version of hame (this build supports schema {SCHEMA_VERSION})"
    )]
    NewerSchema,
    #[error("migrating the database: {0}")]
    Migration(rusqlite_migration::Error),
    #[error("stored event could not be read: {0}")]
    Decode(#[from] EventDecodeError),
    #[error("database is corrupt: {0}")]
    Corrupt(String),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("could not create {path}: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the store has shut down")]
    Closed,
}

/// How a store error reaches a client: the code says what kind of failure it is, the
/// message is the error's own.
impl From<StoreError> for ErrorBody {
    fn from(error: StoreError) -> ErrorBody {
        let code = match &error {
            StoreError::NotFound(_)
            | StoreError::ProviderNotFound(_)
            | StoreError::ProjectNotFound(_) => ErrorCode::NotFound,
            StoreError::InputNotWaiting(_)
            | StoreError::NotChangeable(_)
            | StoreError::InvalidEvent(_)
            | StoreError::ProviderExists(_) => ErrorCode::InvalidParams,
            StoreError::Closed => ErrorCode::ShuttingDown,
            StoreError::NewerSchema
            | StoreError::Migration(_)
            | StoreError::Decode(_)
            | StoreError::Corrupt(_)
            | StoreError::Sqlite(_)
            | StoreError::CreateDir { .. } => {
                tracing::warn!(%error, "store error");
                ErrorCode::Internal
            }
        };

        ErrorBody::new(code, error.to_string())
    }
}

impl From<rusqlite_migration::Error> for StoreError {
    fn from(error: rusqlite_migration::Error) -> Self {
        match error {
            rusqlite_migration::Error::MigrationDefinition(
                MigrationDefinitionError::DatabaseTooFarAhead,
            ) => StoreError::NewerSchema,
            error => StoreError::Migration(error),
        }
    }
}
