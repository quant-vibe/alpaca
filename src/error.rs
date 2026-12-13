//! Typed error definitions and zero-dependency secret-redaction helpers for `alpaca-markets`.

use thiserror::Error;

/// Maximum length of broker error body snippets surfaced in typed errors.
pub const MAX_ERROR_BODY_CHARS: usize = 300;

/// Maximum raw UTF-8 byte window inspected before secret redaction and whitespace compaction.
const MAX_RAW_ERROR_BODY_BYTES: usize = 8 * 1024;

/// Typed errors returned by the Alpaca client, endpoint/config checks, and domain validators.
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

fn is_token_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b',' | b';' | b'"' | b'\'' | b'&' | b'#' | b')' | b']' | b'}' | b'>' | b'<'
        )
}

/// Redact values following case-insensitive prefixes such as `APCA-API-KEY-ID:` or `Bearer `.
fn redact_after_prefix(input: &str, prefix_lower: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;

    while let Some(rel) = lower[cursor..].find(prefix_lower) {
        let match_start = cursor + rel;
        let after_prefix = match_start + prefix_lower.len();
        out.push_str(&input[cursor..after_prefix]);

        // Skip optional separator spaces/tabs or quotes immediately following the prefix.
        let mut val_start = after_prefix;
        while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
            out.push(bytes[val_start] as char);
            val_start += 1;
        }
        let mut val_end = val_start;
        while val_end < bytes.len() && !is_token_delimiter(bytes[val_end]) {
            val_end += 1;
        }
        if val_end > val_start {
            out.push_str("[REDACTED]");
        }
        cursor = val_end;
    }
    out.push_str(&input[cursor..]);
    out
}

/// Redact embedded URI userinfo (`scheme://user:pass@host` -> `scheme://[REDACTED]@host`).
fn redact_uri_userinfo(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;

    while let Some(rel) = input[cursor..].find("://") {
        let auth_start = cursor + rel + 3;
        out.push_str(&input[cursor..auth_start]);

        // Scan until whitespace, slash, query, or fragment to bound authority section.
        let mut auth_end = auth_start;
        while auth_end < bytes.len()
            && !bytes[auth_end].is_ascii_whitespace()
            && !matches!(bytes[auth_end], b'/' | b'?' | b'#' | b'"' | b'\'' | b'>')
        {
            auth_end += 1;
        }
        let authority = &input[auth_start..auth_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("[REDACTED]@");
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
        cursor = auth_end;
    }
    out.push_str(&input[cursor..]);
    out
}

/// Redact sensitive query parameter values (`?api_key=...`, `&token=...`, etc.).
fn redact_query_params(input: &str, keys: &[&str]) -> String {
    let mut out = input.to_string();
    for key in keys {
        let mut next = String::with_capacity(out.len());
        let lower = out.to_ascii_lowercase();
        let needle = format!("{key}=");
        let bytes = out.as_bytes();
        let mut cursor = 0usize;

        while let Some(rel) = lower[cursor..].find(&needle) {
            let start = cursor + rel;
            let boundary_ok = start == 0
                || matches!(
                    bytes[start - 1],
                    b'?' | b'&' | b';' | b' ' | b'\t' | b'\n' | b'\r'
                );
            let val_start = start + needle.len();
            if !boundary_ok {
                next.push_str(&out[cursor..val_start]);
                cursor = val_start;
                continue;
            }
            next.push_str(&out[cursor..val_start]);
            let mut val_end = val_start;
            while val_end < bytes.len() && !is_token_delimiter(bytes[val_end]) {
                val_end += 1;
            }
            if val_end > val_start {
                next.push_str("[REDACTED]");
            }
            cursor = val_end;
        }
        next.push_str(&out[cursor..]);
        out = next;
    }
    out
}

/// Redact explicit secret strings, Alpaca auth headers, Bearer/Basic tokens, URI userinfo, and
/// sensitive query parameter values from diagnostic text (zero external dependencies).
pub fn redact_secrets(input: &str, secrets: &[&str]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = input.to_string();
    for secret in secrets {
        let trimmed = secret.trim();
        if trimmed.len() >= 4 {
            out = out.replace(trimmed, "[REDACTED]");
        }
    }
    for prefix in [
        "apca-api-key-id:",
        "apca-api-key-id=",
        "apca-api-secret-key:",
        "apca-api-secret-key=",
        "authorization: bearer",
        "authorization: basic",
        "bearer ",
    ] {
        out = redact_after_prefix(&out, prefix);
    }
    out = redact_uri_userinfo(&out);
    out = redact_query_params(
        &out,
        &[
            "api_key",
            "api_secret",
            "secret",
            "token",
            "access_token",
            "apikey",
        ],
    );
    out
}

/// Truncate an error body to a bounded UTF-8 safe prefix before scrubbing known secrets and
/// collapsing whitespace.
pub fn sanitize_error_body(body: &str, secrets: &[&str]) -> String {
    let trimmed = body.trim_start();
    let (bounded, raw_truncated) = if trimmed.len() > MAX_RAW_ERROR_BODY_BYTES {
        let mut end = MAX_RAW_ERROR_BODY_BYTES;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        (&trimmed[..end], true)
    } else {
        (trimmed, false)
    };
    let scrubbed = redact_secrets(bounded, secrets);
    let mut compact = String::new();
    let mut char_count = 0usize;
    let mut char_truncated = false;
    for word in scrubbed.split_whitespace() {
        if !compact.is_empty() {
            if char_count == MAX_ERROR_BODY_CHARS {
                char_truncated = true;
                break;
            }
            compact.push(' ');
            char_count += 1;
        }
        for ch in word.chars() {
            if char_count == MAX_ERROR_BODY_CHARS {
                char_truncated = true;
                break;
            }
            compact.push(ch);
            char_count += 1;
        }
        if char_truncated {
            break;
        }
    }
    if char_truncated || raw_truncated {
        compact.push_str("...");
    }
    compact
}

/// Parse an HTTP `Retry-After` header value per RFC 9110 §10.2.3, accepting either
/// non-negative delay-seconds (`"120"`) or an IMF-fixdate / RFC 2822 HTTP-date
/// (`"Wed, 21 Oct 2026 07:28:00 GMT"`). Past dates clamp to `0`.
pub fn parse_retry_after_secs(raw: &str, now: chrono::DateTime<chrono::Utc>) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs);
    }
    chrono::DateTime::parse_from_rfc2822(trimmed)
        .ok()
        .map(|dt| (dt.with_timezone(&chrono::Utc) - now).num_seconds().max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets_headers_uri_creds_and_truncates_body() {
        let raw = "invalid key PK_SECRET_12345 with secret SK_TOP_99999";
        let scrubbed = redact_secrets(raw, &["PK_SECRET_12345", "SK_TOP_99999", ""]);
        assert!(!scrubbed.contains("PK_SECRET_12345"));
        assert!(!scrubbed.contains("SK_TOP_99999"));
        assert!(scrubbed.contains("[REDACTED]"));

        // Pattern-only scrubbing (empty explicit secrets) must still redact Alpaca headers,
        // URI userinfo, query secrets, and Bearer tokens.
        let leaked = "APCA-API-KEY-ID: PKSECRETKEY0123456789 APCA-API-SECRET-KEY: super-secret-value-xyz https://u:pw@example.com/v2?api_key=abc1234&token=tok9999 Authorization: Bearer sk-abcdefghijklmnop1234";
        let pattern_only = redact_secrets(leaked, &[]);
        assert!(!pattern_only.contains("PKSECRETKEY0123456789"));
        assert!(!pattern_only.contains("super-secret-value-xyz"));
        assert!(!pattern_only.contains("u:pw"));
        assert!(!pattern_only.contains("abc1234"));
        assert!(!pattern_only.contains("tok9999"));
        assert!(!pattern_only.contains("sk-abcdefghijklmnop1234"));
        assert!(pattern_only.contains("example.com/v2"));

        let long = "x".repeat(MAX_ERROR_BODY_CHARS + 50);
        let sanitized = sanitize_error_body(&long, &[]);
        assert!(sanitized.ends_with("..."));
        assert_eq!(sanitized.chars().count(), MAX_ERROR_BODY_CHARS + 3);
    }

    #[test]
    fn sanitize_error_body_bounds_utf8_prefix_and_redacts_spanning_secret() {
        let prefix = "a".repeat(MAX_ERROR_BODY_CHARS - 5);
        let spanning_secret = "PK_SPANNING_SECRET_TOKEN_987654321";
        let tail = "é".repeat(MAX_RAW_ERROR_BODY_BYTES);
        let raw = format!("{prefix} {spanning_secret} {tail}");
        let sanitized = sanitize_error_body(&raw, &[spanning_secret]);
        assert!(sanitized.ends_with("..."));
        assert_eq!(sanitized.chars().count(), MAX_ERROR_BODY_CHARS + 3);
        assert!(!sanitized.contains("PK_SPANNING"));
        assert!(!sanitized.contains(spanning_secret));
    }
}
