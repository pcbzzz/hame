//! Mapping OpenAI API errors to [`ErrorKind`]s.

use reqwest::header::HeaderMap;

use super::api::{ErrorObject, ErrorResponse};
use crate::http::{retry_after, truncate};
use crate::provider::{ErrorKind, LlmError};

impl ErrorObject {
    /// The kind for the error's code or type, if either names one.
    fn kind(&self) -> Option<ErrorKind> {
        let code = self.code.as_deref().unwrap_or("");
        let error_type = self.error_type.as_deref().unwrap_or("");
        let named = |names: &[&str]| names.contains(&code) || names.contains(&error_type);

        // Quota and spending limits come as 429s too, but waiting won't fix them.
        if named(&[
            "insufficient_quota",
            "credit_balance_exhausted",
            "organization_spend_limit_exceeded",
            "project_spend_limit_exceeded",
            "organization_usage_limit_exceeded",
        ]) {
            Some(ErrorKind::SpendCap)
        } else if named(&["rate_limit_exceeded", "rate_limit_error", "slow_down"]) {
            Some(ErrorKind::RateLimited)
        } else if named(&["server_is_overloaded", "service_unavailable_error"]) {
            Some(ErrorKind::Overloaded)
        } else if named(&["invalid_api_key"]) {
            Some(ErrorKind::Authentication)
        } else if named(&["invalid_request_error", "invalid_prompt"]) {
            Some(ErrorKind::InvalidRequest)
        } else if named(&["server_error"]) {
            Some(ErrorKind::Server)
        } else {
            None
        }
    }
}

/// A mid-stream error, from an `error` event or a failed response.
impl From<ErrorObject> for LlmError {
    fn from(error: ErrorObject) -> Self {
        LlmError::new(error.kind().unwrap_or(ErrorKind::Server), error.message)
    }
}

/// The kind for an HTTP status, when the body doesn't name the error.
fn kind_for_status(status: u16) -> ErrorKind {
    match status {
        400 => ErrorKind::InvalidRequest,
        401 => ErrorKind::Authentication,
        403 => ErrorKind::Permission,
        404 => ErrorKind::NotFound,
        413 => ErrorKind::RequestTooLarge,
        429 => ErrorKind::RateLimited,
        503 => ErrorKind::Overloaded,
        _ => ErrorKind::Server,
    }
}

/// Builds the error for a non-success HTTP response.
pub(crate) fn from_response(status: u16, headers: &HeaderMap, body: &str) -> LlmError {
    let parsed = serde_json::from_str::<ErrorResponse>(body)
        .map(|r| r.error)
        .or_else(|_| serde_json::from_str::<ErrorObject>(body))
        .ok();

    let (kind, message) = match parsed {
        Some(error) => (
            error.kind().unwrap_or_else(|| kind_for_status(status)),
            error.message,
        ),
        None => (
            kind_for_status(status),
            format!("HTTP {status}: {}", truncate(body, 300)),
        ),
    };

    LlmError {
        kind,
        message,
        status: Some(status),
        retry_after: retry_after(headers),
    }
}
