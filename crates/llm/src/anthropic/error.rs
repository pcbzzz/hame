//! Mapping Anthropic API errors to [`ErrorKind`]s.

use std::time::Duration;

use reqwest::header::HeaderMap;
use serde_json::Value;

use crate::provider::{ErrorKind, LlmError};

/// The kind for an API error `type`, as sent in error bodies and mid-stream `error` events.
pub(crate) fn kind_for_type(error_type: &str) -> ErrorKind {
    match error_type {
        "invalid_request_error" => ErrorKind::InvalidRequest,
        "authentication_error" => ErrorKind::Authentication,
        "permission_error" => ErrorKind::Permission,
        "not_found_error" => ErrorKind::NotFound,
        "billing_error" => ErrorKind::Billing,
        "request_too_large" => ErrorKind::RequestTooLarge,
        "rate_limit_error" => ErrorKind::RateLimited,
        "overloaded_error" => ErrorKind::Overloaded,
        "api_error" => ErrorKind::Server,
        _ => ErrorKind::Server,
    }
}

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
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let error = parsed.as_ref().and_then(|v| v.get("error"));
    let error_type = error.and_then(|e| e.get("type")).and_then(Value::as_str);
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("HTTP {status}: {}", truncate(body, 300)));
    let mut kind = error_type.map_or_else(|| kind_for_status(status), kind_for_type);

    let retry_after = retry_after(headers);
    // A spend cap is a 429 too, but waiting won't fix it. It's marked by an error code and
    // comes without a retry-after.
    let spend_cap = error
        .and_then(|e| e.get("error_code"))
        .and_then(Value::as_str)
        .is_some_and(|code| code == "enforced_spend_limit_reached");
    if spend_cap {
        kind = ErrorKind::SpendCap;
    }

    LlmError {
        kind,
        message,
        status: Some(status),
        retry_after,
    }
}

/// Builds the error for a mid-stream `error` event.
pub(crate) fn from_stream_event(data: &Value) -> LlmError {
    let error = data.get("error");
    let error_type = error
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("api_error");
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("error event without a message");
    LlmError::new(kind_for_type(error_type), message)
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
    fn overloaded_and_bad_requests() {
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
