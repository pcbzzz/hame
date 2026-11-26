//! The provider interface and error classification shared by every adapter.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::types::{Event, ProviderId, Request};

/// Events from one model response, in order. The stream ends after `Event::Done` or an
/// error. Dropping the receiver cancels the request.
pub type EventStream = mpsc::Receiver<Result<Event, LlmError>>;

/// A model API. Object-safe, so the agent loop can hold `Box<dyn Provider>`.
pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;

    /// Starts a streaming request. Errors before any output (bad request, auth, rate
    /// limit) are returned here; errors mid-stream arrive on the stream.
    fn stream<'a>(
        &'a self,
        request: &'a Request,
    ) -> Pin<Box<dyn Future<Output = Result<EventStream, LlmError>> + Send + 'a>>;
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
