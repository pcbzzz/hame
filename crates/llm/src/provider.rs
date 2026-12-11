//! The provider interface and error classification shared by every adapter.

use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use hame_proto::control::provider::ModelInfo;

use crate::types::{Event, Request};

/// Events from one model response, in order, read from the provider as they're polled.
/// The stream ends after `Event::Done` or an error. Dropping it cancels the request.
pub type EventStream = BoxStream<'static, Result<Event, LlmError>>;

/// A model API. Object-safe, so the agent loop can hold `Arc<dyn Provider>`.
pub trait Provider: Send + Sync + std::fmt::Debug {
    /// Starts a streaming request. Errors before any output (bad request, auth, rate
    /// limit) are returned here; errors mid-stream arrive on the stream.
    fn stream<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<EventStream, LlmError>>;

    /// Checks the provider accepts its secret, with a call that costs nothing.
    /// Whether the provider can compact a conversation itself (`Request::compact`).
    fn compacts(&self) -> bool {
        false
    }

    fn verify(&self) -> BoxFuture<'_, Result<(), LlmError>>;

    /// The models the provider offers, as its API reports them.
    fn models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, LlmError>>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct LlmError {
    pub kind: ErrorKind,
    pub message: String,
    /// HTTP status, if the error came from a response.
    pub status: Option<u16>,
    /// How long the provider asked us to wait before retrying.
    pub retry_after: Option<Duration>,
}

impl LlmError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            status: None,
            retry_after: None,
        }
    }

    /// A connection that failed or dropped.
    pub fn network(error: impl std::fmt::Display) -> Self {
        Self::new(ErrorKind::Network, error.to_string())
    }

    /// Something from the provider that couldn't be understood.
    pub fn protocol(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Protocol, message)
    }

    pub fn retryable(&self) -> bool {
        self.kind.retryable()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    RateLimited,
    Overloaded,
    Server,
    /// Connection failed or dropped, including a stream that ended early.
    Network,
    InvalidRequest,
    Authentication,
    Permission,
    NotFound,
    Billing,
    /// A spend cap was reached; waiting won't help until it's raised or resets.
    SpendCap,
    RequestTooLarge,
    /// The provider sent something we couldn't understand.
    Protocol,
}

impl ErrorKind {
    /// Whether the same request may succeed if tried again later.
    pub fn retryable(self) -> bool {
        matches!(
            self,
            ErrorKind::RateLimited | ErrorKind::Overloaded | ErrorKind::Server | ErrorKind::Network
        )
    }
}
