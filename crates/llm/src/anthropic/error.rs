//! Mapping Anthropic API errors to [`ErrorKind`]s.

use std::time::Duration;

use reqwest::header::HeaderMap;

use super::api::{ErrorBody, ErrorResponse};
use crate::provider::{ErrorKind, LlmError};

impl ErrorBody {
    /// The kind for the error's `type`, as sent in error bodies and mid-stream `error`
    /// events.
    fn kind(&self) -> ErrorKind {
        match self.error_type.as_str() {
            "invalid_request_error" => ErrorKind::InvalidRequest,
            "authentication_error" => ErrorKind::Authentication,
            "permission_error" => ErrorKind::Permission,
            "not_found_error" => ErrorKind::NotFound,
            "billing_error" => ErrorKind::Billing,
            "request_too_large" => ErrorKind::RequestTooLarge,
            "rate_limit_error" => ErrorKind::RateLimited,
            "overloaded_error" => ErrorKind::Overloaded,
            _ => ErrorKind::Server,
        }
    }
}

/// The kind for an HTTP status, when the body doesn't name the error.
fn kind_for_status(status: u16) -> ErrorKind {
    match status {
        400 => ErrorKind::InvalidRequest,
        401 => ErrorKind::Authentication,
        402 => ErrorKind::Billing,
        403 => ErrorKind::Permission,
        404 => ErrorKind::NotFound,
        413 => ErrorKind::RequestTooLarge,
        429 => ErrorKind::RateLimited,
        529 => ErrorKind::Overloaded,
        _ => ErrorKind::Server,
    }
}

/// Builds the error for a non-success HTTP response.
pub(crate) fn from_response(status: u16, headers: &HeaderMap, body: &str) -> LlmError {
    let parsed = serde_json::from_str::<ErrorResponse>(body).ok();
    let retry_after = retry_after(headers);

    let (kind, message) = match parsed {
        // A spend cap is a 429 too, but waiting won't fix it. It's marked by an error code
        // and comes without a retry-after.
        Some(ErrorResponse { error })
            if error.error_code.as_deref() == Some("enforced_spend_limit_reached") =>
        {
            (ErrorKind::SpendCap, error.message)
        }
        Some(ErrorResponse { error }) => (error.kind(), error.message),
        None => (
            kind_for_status(status),
            format!("HTTP {status}: {}", truncate(body, 300)),
        ),
    };

    LlmError {
        kind,
        message,
        status: Some(status),
        retry_after,
    }
}

/// A mid-stream `error` event.
impl From<ErrorBody> for LlmError {
    fn from(error: ErrorBody) -> Self {
        LlmError::new(error.kind(), error.message)
    }
}

/// `retry-after` in seconds. (Anthropic sends whole seconds; HTTP dates aren't used.)
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get("retry-after")?.to_str().ok()?.trim();
    value
        .parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64)
}

fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.insert(*k, HeaderValue::from_str(v).unwrap());
        }
        map
    }

    #[test]
    fn rate_limit_with_retry_after_is_retryable() {
        let body = r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#;
        let e = from_response(429, &headers(&[("retry-after", "12")]), body);
        assert_eq!(e.kind, ErrorKind::RateLimited);
        assert!(e.retryable());
        assert_eq!(e.retry_after, Some(Duration::from_secs(12)));
        assert_eq!(e.message, "slow down");
    }

    #[test]
    fn spend_cap_is_not_retryable() {
        let body = r#"{"type":"error","error":{"type":"rate_limit_error","error_code":"enforced_spend_limit_reached","message":"cap"}}"#;
        let e = from_response(429, &HeaderMap::new(), body);
        assert_eq!(e.kind, ErrorKind::SpendCap);
        assert!(!e.retryable());
    }

    #[test]
    fn overload_is_retryable_and_a_bad_request_is_not() {
        let e = from_response(
            529,
            &HeaderMap::new(),
            r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        );
        assert!(e.retryable());
        let e = from_response(
            400,
            &HeaderMap::new(),
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#,
        );
        assert_eq!(e.kind, ErrorKind::InvalidRequest);
        assert!(!e.retryable());
    }

    #[test]
    fn non_json_bodies_fall_back_to_the_status() {
        let e = from_response(502, &HeaderMap::new(), "<html>bad gateway</html>");
        assert_eq!(e.kind, ErrorKind::Server);
        assert!(e.message.contains("502"));
    }
}
