//! Typed error definitions and secret-redaction helpers for `alpaca-markets`.

use thiserror::Error;

/// Maximum length of broker error body snippets surfaced in typed errors.
pub const MAX_ERROR_BODY_CHARS: usize = 300;

/// Typed errors returned by [`crate::AlpacaClient`] and domain validators.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AlpacaError {
    /// Live trading was requested without explicit opt-in (`ALPACA_ALLOW_LIVE_TRADING=1`).
    #[error("live execution locked: {0}")]
    LiveExecutionLocked(String),

    /// Missing credentials, paper/live key mismatch, or HTTP 401/403 response.
    #[error("authentication error: {0}")]
    Auth(String),

    /// Base URL failed host allowlist or paper/live isolation checks.
    #[error("invalid endpoint: {0}")]
    InvalidEndpoint(String),

    /// Client-side domain validation failure (e.g., prediction price bounds, YES/NO conflict).
    #[error("validation error: {0}")]
    Validation(String),

    /// Broker rejected an order submission, cancel, or replacement (HTTP 400/403/409/422).
    #[error("order rejected (HTTP {status}): {message}")]
    OrderRejected { status: u16, message: String },

    /// Requested resource was not found (HTTP 404).
    #[error("not found: {0}")]
    NotFound(String),

    /// Broker rate limit reached (HTTP 429).
    #[error("rate limited: {message}")]
    RateLimited {
        retry_after_secs: Option<u64>,
        message: String,
    },

    /// Transport, timeout, or upstream 5xx error.
    #[error("http error: {0}")]
    Http(String),

    /// Response deserialization or malformed field error.
    #[error("parse error: {0}")]
    Parse(String),
}

/// Redact any occurrence of non-empty secret strings from diagnostic text.
pub fn redact_secrets(input: &str, secrets: &[&str]) -> String {
    let mut out = input.to_string();
    for secret in secrets {
        let trimmed = secret.trim();
        if trimmed.len() >= 4 {
            out = out.replace(trimmed, "[REDACTED]");
        }
    }
    out
}

/// Truncate an error body to a bounded UTF-8 safe prefix and scrub known secrets.
pub fn sanitize_error_body(body: &str, secrets: &[&str]) -> String {
    let scrubbed = redact_secrets(body, secrets);
    let compact: String = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= MAX_ERROR_BODY_CHARS {
        compact
    } else {
        let truncated: String = compact.chars().take(MAX_ERROR_BODY_CHARS).collect();
        format!("{truncated}...")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets_and_truncates_body() {
        let raw = "invalid key PK_SECRET_12345 with secret SK_TOP_99999";
        let scrubbed = redact_secrets(raw, &["PK_SECRET_12345", "SK_TOP_99999", ""]);
        assert!(!scrubbed.contains("PK_SECRET_12345"));
        assert!(!scrubbed.contains("SK_TOP_99999"));
        assert!(scrubbed.contains("[REDACTED]"));

        let long = "x".repeat(MAX_ERROR_BODY_CHARS + 50);
        let sanitized = sanitize_error_body(&long, &[]);
        assert!(sanitized.ends_with("..."));
        assert_eq!(sanitized.chars().count(), MAX_ERROR_BODY_CHARS + 3);
    }
}
