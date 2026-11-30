//! What every provider's HTTP responses share.

use std::time::Duration;

use reqwest::header::HeaderMap;

/// `retry-after` in seconds. (HTTP dates aren't used by the providers we talk to.)
pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get("retry-after")?.to_str().ok()?.trim();

    value
        .parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64)
}

/// The first `max` characters of `s`, for quoting a body in an error.
pub(crate) fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}
