use std::path::PathBuf;

use hame_proto::control::session::{EventDecodeError, InputId, SessionId};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("session {0} not found")]
    NotFound(SessionId),
    #[error("credential {0} not found")]
    CredentialNotFound(String),
    #[error("project {0} isn't added")]
    ProjectNotFound(String),
    /// The inbox item was already delivered or cancelled (or never existed).
    #[error("message {0} is no longer waiting")]
    InputNotWaiting(InputId),
    #[error("invalid event: {0}")]
    InvalidEvent(String),
    #[error(
        "the database was written by a newer version of hame (schema {found}, this build supports {supported})"
    )]
    NewerSchema { found: u32, supported: u32 },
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
            | StoreError::CredentialNotFound(_)
            | StoreError::ProjectNotFound(_) => ErrorCode::NotFound,
            StoreError::InputNotWaiting(_) | StoreError::InvalidEvent(_) => {
                ErrorCode::InvalidParams
            }
            StoreError::Closed => ErrorCode::ShuttingDown,
            StoreError::NewerSchema { .. }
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
