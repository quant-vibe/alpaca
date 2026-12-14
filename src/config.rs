//! Environment, credential isolation, and strict SSRF/paper-vs-live endpoint validation.

use crate::error::{redact_secrets, AlpacaError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::time::Duration;
use url::{Host, Url};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Canonical Alpaca Paper Trading API v2 base URL.
pub const ALPACA_PAPER_BASE_URL: &str = "https://paper-api.alpaca.markets";
/// Canonical Alpaca Live Trading API v2 base URL.
pub const ALPACA_LIVE_BASE_URL: &str = "https://api.alpaca.markets";
/// Canonical Alpaca Market Data v2 base URL.
pub const ALPACA_DATA_BASE_URL: &str = "https://data.alpaca.markets";
/// Environment variable that must be set to `"1"` to unlock live trading via [`AlpacaCredentials::from_env`].
pub const ALPACA_ALLOW_LIVE_TRADING_ENV: &str = "ALPACA_ALLOW_LIVE_TRADING";

/// Strict production Alpaca host allowlist.
pub const ALLOWED_ALPACA_HOSTS: &[&str] = &[
    "paper-api.alpaca.markets",
    "api.alpaca.markets",
    "data.alpaca.markets",
];

/// Read and trim an environment variable from `env_override` (if provided) or process env.
pub fn env_lookup(key: &str, env_override: Option<&HashMap<String, String>>) -> String {
    match env_override {
        Some(map) => map.get(key).cloned().unwrap_or_default(),
        None => std::env::var(key).unwrap_or_default(),
    }
    .trim()
    .to_string()
}

/// Return `true` when `base_url` parses to one of Alpaca's production trading hosts
/// (`api.alpaca.markets` or `paper-api.alpaca.markets`).
pub fn is_real_alpaca_host(base_url: &str) -> bool {
    Url::parse(base_url.trim()).ok().is_some_and(|u| {
        u.host_str().is_some_and(|h| {
            h.eq_ignore_ascii_case("api.alpaca.markets")
                || h.eq_ignore_ascii_case("paper-api.alpaca.markets")
        })
    })
}

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 5;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 15;

/// Execution environment: strictly segregated Paper vs Live.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlpacaEnvironment {
    Paper,
    Live,
}

impl AlpacaEnvironment {
    /// Parse `"paper"` or `"live"` (case-insensitive).
    pub fn parse(raw: &str) -> Result<Self, AlpacaError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "paper" => Ok(Self::Paper),
            "live" => Ok(Self::Live),
            other => Err(AlpacaError::Auth(format!(
                "unsupported Alpaca environment: {other:?}"
            ))),
        }
    }

    #[inline]
    pub fn is_paper(self) -> bool {
        matches!(self, Self::Paper)
    }

    #[inline]
    pub fn is_live(self) -> bool {
        matches!(self, Self::Live)
    }

    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Paper => "paper",
            Self::Live => "live",
        }
    }

    #[inline]
    pub fn default_trading_url(self) -> &'static str {
        match self {
            Self::Paper => ALPACA_PAPER_BASE_URL,
            Self::Live => ALPACA_LIVE_BASE_URL,
        }
    }

    #[inline]
    pub fn allowed_trading_host(self) -> &'static str {
        match self {
            Self::Paper => "paper-api.alpaca.markets",
            Self::Live => "api.alpaca.markets",
        }
    }
}

/// Strictly enforce `PK*` (paper) vs `AK*` (live) Alpaca key prefix partitioning.
pub fn validate_key_prefix(
    api_key: &str,
    environment: AlpacaEnvironment,
) -> Result<(), AlpacaError> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Err(AlpacaError::Auth(format!(
            "missing Alpaca API key for {} mode",
            environment.as_str()
        )));
    }
    let key_upper = trimmed.to_ascii_uppercase();
    if environment.is_paper() && key_upper.starts_with("AK") {
        return Err(AlpacaError::Auth(
            "refusing live Alpaca key (AK...) in paper mode".to_string(),
        ));
    }
    if !environment.is_paper() && key_upper.starts_with("PK") {
        return Err(AlpacaError::Auth(
            "refusing paper Alpaca key (PK...) in live mode".to_string(),
        ));
    }
    Ok(())
}

/// Environment-isolated Alpaca API credentials with redacted `Debug` output and automatic
/// zeroization on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct AlpacaCredentials {
    api_key: String,
    api_secret: String,
}

impl Zeroize for AlpacaCredentials {
    fn zeroize(&mut self) {
        self.api_key.zeroize();
        self.api_secret.zeroize();
    }
}

impl Drop for AlpacaCredentials {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for AlpacaCredentials {}

impl fmt::Debug for AlpacaCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlpacaCredentials")
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .finish()
    }
}

impl AlpacaCredentials {
    /// Validate non-empty credentials, reject ASCII control bytes, and enforce fail-closed
    /// `PK`/`AK` prefix isolation for `environment`.
    pub fn validate_for(&self, environment: AlpacaEnvironment) -> Result<(), AlpacaError> {
        if self.api_key.bytes().any(|b| b.is_ascii_control())
            || self.api_secret.bytes().any(|b| b.is_ascii_control())
        {
            return Err(AlpacaError::Auth(
                "Alpaca credentials must not contain ASCII control characters".to_string(),
            ));
        }
        if self.api_key.is_empty() || self.api_secret.is_empty() {
            return Err(AlpacaError::Auth(format!(
                "missing Alpaca API key/secret for {} mode",
                environment.as_str()
            )));
        }
        validate_key_prefix(&self.api_key, environment)
    }

    /// Construct credentials enforcing non-empty values, pre-trim ASCII control-char rejection,
    /// and fail-closed `PK`/`AK` prefix isolation.
    pub fn new(
        environment: AlpacaEnvironment,
        api_key: impl Into<String>,
        api_secret: impl Into<String>,
    ) -> Result<Self, AlpacaError> {
        let mut raw_key = api_key.into();
        let mut raw_secret = api_secret.into();
        if raw_key.bytes().any(|b| b.is_ascii_control())
            || raw_secret.bytes().any(|b| b.is_ascii_control())
        {
            raw_key.zeroize();
            raw_secret.zeroize();
            return Err(AlpacaError::Auth(
                "Alpaca credentials must not contain ASCII control characters".to_string(),
            ));
        }
        let creds = Self {
            api_key: raw_key.trim().to_string(),
            api_secret: raw_secret.trim().to_string(),
        };
        raw_key.zeroize();
        raw_secret.zeroize();
        creds.validate_for(environment)?;
        Ok(creds)
    }

    /// Load credentials from strictly isolated environment variables (`ALPACA_PAPER_*` vs
    /// `ALPACA_LIVE_*`). Live mode fails closed unless `ALPACA_ALLOW_LIVE_TRADING=1`.
    pub fn from_env(
        environment: AlpacaEnvironment,
        env_override: Option<&HashMap<String, String>>,
    ) -> Result<(Self, bool), AlpacaError> {
        Self::from_env_with_live_env(environment, env_override, ALPACA_ALLOW_LIVE_TRADING_ENV)
    }

    /// Load credentials from isolated `ALPACA_PAPER_*` / `ALPACA_LIVE_*` environment variables,
    /// requiring `live_unlock_env=1` when `environment` is [`AlpacaEnvironment::Live`].
    pub fn from_env_with_live_env(
        environment: AlpacaEnvironment,
        env_override: Option<&HashMap<String, String>>,
        live_unlock_env: &str,
    ) -> Result<(Self, bool), AlpacaError> {
        let allow_live = env_lookup(live_unlock_env, env_override) == "1";
        if !environment.is_paper() && !allow_live {
            return Err(AlpacaError::LiveExecutionLocked(format!(
                "{live_unlock_env}=1 is required for live Alpaca trading"
            )));
        }

        let (key_var, sec_var) = if environment.is_paper() {
            ("ALPACA_PAPER_API_KEY", "ALPACA_PAPER_SECRET_KEY")
        } else {
            ("ALPACA_LIVE_API_KEY", "ALPACA_LIVE_SECRET_KEY")
        };

        let mut raw_key = match env_override {
            Some(map) => map.get(key_var).cloned().unwrap_or_default(),
            None => std::env::var(key_var).unwrap_or_default(),
        };
        let mut raw_secret = match env_override {
            Some(map) => map.get(sec_var).cloned().unwrap_or_default(),
            None => std::env::var(sec_var).unwrap_or_default(),
        };
        if raw_key.bytes().any(|b| b.is_ascii_control())
            || raw_secret.bytes().any(|b| b.is_ascii_control())
        {
            raw_key.zeroize();
            raw_secret.zeroize();
            return Err(AlpacaError::Auth(
                "Alpaca credentials must not contain ASCII control characters".to_string(),
            ));
        }
        if raw_key.trim().is_empty() || raw_secret.trim().is_empty() {
            raw_key.zeroize();
            raw_secret.zeroize();
            return Err(AlpacaError::Auth(format!(
                "missing {key_var} and {sec_var} for Alpaca {} mode",
                environment.as_str()
            )));
        }

        let creds = Self::new(environment, raw_key, raw_secret)?;
        Ok((creds, allow_live))
    }

    #[inline]
    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    #[inline]
    pub fn api_secret(&self) -> &str {
        &self.api_secret
    }
}

/// Configuration for the Alpaca client.
#[derive(Clone)]
pub struct AlpacaClientConfig {
    pub environment: AlpacaEnvironment,
    pub credentials: AlpacaCredentials,
    pub trading_base_url: String,
    pub data_base_url: String,
    pub allow_live_execution: bool,
    pub allow_loopback_http: bool,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub equity_data_feed: String,
    pub options_data_feed: String,
}

impl fmt::Debug for AlpacaClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlpacaClientConfig")
            .field("environment", &self.environment)
            .field("credentials", &self.credentials)
            .field(
                "trading_base_url",
                &redact_secrets(&self.trading_base_url, &[]),
            )
            .field("data_base_url", &redact_secrets(&self.data_base_url, &[]))
            .field("allow_live_execution", &self.allow_live_execution)
            .field("allow_loopback_http", &self.allow_loopback_http)
            .field("connect_timeout", &self.connect_timeout)
            .field("request_timeout", &self.request_timeout)
            .field("equity_data_feed", &self.equity_data_feed)
            .field("options_data_feed", &self.options_data_feed)
            .finish()
    }
}

impl AlpacaClientConfig {
    /// Build a safe default configuration for the given environment.
    pub fn for_environment(
        environment: AlpacaEnvironment,
        credentials: AlpacaCredentials,
        allow_live_execution: bool,
    ) -> Self {
        Self {
            environment,
            credentials,
            trading_base_url: environment.default_trading_url().to_string(),
            data_base_url: ALPACA_DATA_BASE_URL.to_string(),
            allow_live_execution,
            allow_loopback_http: false,
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            request_timeout: Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS),
            equity_data_feed: "iex".to_string(),
            options_data_feed: "indicative".to_string(),
        }
    }

    /// Build configuration from environment variables (or an explicit env map).
    pub fn from_env(
        environment: AlpacaEnvironment,
        env_override: Option<&HashMap<String, String>>,
    ) -> Result<Self, AlpacaError> {
        let (credentials, allow_live) = AlpacaCredentials::from_env(environment, env_override)?;
        let mut cfg = Self::for_environment(environment, credentials, allow_live);
        let lookup_non_empty = |k: &str| -> Option<String> {
            let v = env_lookup(k, env_override);
            if v.is_empty() {
                None
            } else {
                Some(v)
            }
        };
        if let Some(feed) = lookup_non_empty("ALPACA_EQUITY_DATA_FEED")
            .or_else(|| lookup_non_empty("ALPACA_DATA_FEED"))
        {
            cfg.equity_data_feed = feed.to_ascii_lowercase();
        }
        if let Some(feed) = lookup_non_empty("ALPACA_OPTIONS_DATA_FEED") {
            cfg.options_data_feed = feed.to_ascii_lowercase();
        }
        Ok(cfg)
    }

    /// Override base URLs for local loopback HTTP testing (`http://127.0.0.1:<port>` only).
    pub fn with_loopback_urls(
        mut self,
        trading_base_url: impl Into<String>,
        data_base_url: impl Into<String>,
    ) -> Self {
        self.trading_base_url = trading_base_url.into();
        self.data_base_url = data_base_url.into();
        self.allow_loopback_http = true;
        self
    }

    /// Validate all endpoints, credentials, timeouts, and live-execution invariants (fail-closed).
    pub fn validate(&self) -> Result<(), AlpacaError> {
        if !self.environment.is_paper() && !self.allow_live_execution {
            return Err(AlpacaError::LiveExecutionLocked(
                "live Alpaca client requires allow_live_execution = true".to_string(),
            ));
        }
        self.credentials.validate_for(self.environment)?;
        if self.connect_timeout.is_zero() || self.request_timeout.is_zero() {
            return Err(AlpacaError::Validation(
                "connect_timeout and request_timeout must be non-zero".to_string(),
            ));
        }
        validate_trading_url(
            &self.trading_base_url,
            self.environment,
            self.allow_loopback_http,
        )?;
        validate_data_url(&self.data_base_url, self.allow_loopback_http)?;
        Ok(())
    }
}

fn parse_clean_base_url(raw: &str) -> Result<Url, AlpacaError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(AlpacaError::InvalidEndpoint(
            "endpoint URL must not be empty".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|e| {
        AlpacaError::InvalidEndpoint(format!(
            "invalid URL: {}",
            redact_secrets(&e.to_string(), &[])
        ))
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AlpacaError::InvalidEndpoint(
            "endpoint URL must not embed credentials".to_string(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(AlpacaError::InvalidEndpoint(
            "endpoint URL must not include query string or fragment".to_string(),
        ));
    }
    Ok(parsed)
}

fn is_strict_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// Strictly validate an Alpaca Trading API base URL against the environment's host allowlist,
/// returning the parsed [`Url`].
pub fn validate_trading_url_parsed(
    raw: &str,
    environment: AlpacaEnvironment,
    allow_loopback_http: bool,
) -> Result<Url, AlpacaError> {
    let parsed = parse_clean_base_url(raw)?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| AlpacaError::InvalidEndpoint("endpoint missing host".to_string()))?
        .to_ascii_lowercase();
    if host.ends_with('.') {
        return Err(AlpacaError::InvalidEndpoint(
            "trading endpoint host must not end with a trailing dot".to_string(),
        ));
    }
    let path = parsed.path().trim_end_matches('/');

    match scheme {
        "https" => {
            if !matches!(parsed.port(), None | Some(443)) {
                return Err(AlpacaError::InvalidEndpoint(format!(
                    "unexpected HTTPS port on trading endpoint (port={:?})",
                    parsed.port()
                )));
            }
            let expected_host = environment.allowed_trading_host();
            if host != expected_host {
                return Err(AlpacaError::InvalidEndpoint(format!(
                    "trading host {host:?} is not allowed for {} mode (expected {expected_host:?})",
                    environment.as_str()
                )));
            }
            if !path.is_empty() {
                return Err(AlpacaError::InvalidEndpoint(format!(
                    "trading base URL must not include a path prefix (got {path:?})"
                )));
            }
            Ok(parsed)
        }
        "http" => {
            if !allow_loopback_http || !is_strict_loopback(&parsed) {
                return Err(AlpacaError::InvalidEndpoint(format!(
                    "non-HTTPS trading endpoint host {host:?} rejected by host allowlist"
                )));
            }
            let path_lower = path.to_ascii_lowercase();
            if environment.is_paper() && path_lower.split('/').any(|seg| seg == "live") {
                return Err(AlpacaError::InvalidEndpoint(
                    "refusing /live loopback endpoint in paper mode".to_string(),
                ));
            }
            if !environment.is_paper() && path_lower.split('/').any(|seg| seg == "paper") {
                return Err(AlpacaError::InvalidEndpoint(
                    "refusing /paper loopback endpoint in live mode".to_string(),
                ));
            }
            Ok(parsed)
        }
        other => Err(AlpacaError::InvalidEndpoint(format!(
            "unsupported URL scheme {other:?} for Alpaca trading endpoint"
        ))),
    }
}

/// Strictly validate an Alpaca Trading API base URL against the environment's host allowlist.
pub fn validate_trading_url(
    raw: &str,
    environment: AlpacaEnvironment,
    allow_loopback_http: bool,
) -> Result<String, AlpacaError> {
    let parsed = validate_trading_url_parsed(raw, environment, allow_loopback_http)?;
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Strictly validate an Alpaca Market Data API base URL against `data.alpaca.markets`,
/// returning the parsed [`Url`].
pub fn validate_data_url_parsed(raw: &str, allow_loopback_http: bool) -> Result<Url, AlpacaError> {
    let parsed = parse_clean_base_url(raw)?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| AlpacaError::InvalidEndpoint("data endpoint missing host".to_string()))?
        .to_ascii_lowercase();
    if host.ends_with('.') {
        return Err(AlpacaError::InvalidEndpoint(
            "data endpoint host must not end with a trailing dot".to_string(),
        ));
    }
    let path = parsed.path().trim_end_matches('/');

    match scheme {
        "https" => {
            if !matches!(parsed.port(), None | Some(443)) {
                return Err(AlpacaError::InvalidEndpoint(format!(
                    "unexpected HTTPS port on data endpoint (port={:?})",
                    parsed.port()
                )));
            }
            if host != "data.alpaca.markets" {
                return Err(AlpacaError::InvalidEndpoint(format!(
                    "data host {host:?} is not allowed (expected \"data.alpaca.markets\")"
                )));
            }
            if !path.is_empty() {
                return Err(AlpacaError::InvalidEndpoint(format!(
                    "data base URL must not include a path prefix (got {path:?})"
                )));
            }
            Ok(parsed)
        }
        "http" => {
            if !allow_loopback_http || !is_strict_loopback(&parsed) {
                return Err(AlpacaError::InvalidEndpoint(format!(
                    "non-HTTPS data endpoint host {host:?} rejected by host allowlist"
                )));
            }
            Ok(parsed)
        }
        other => Err(AlpacaError::InvalidEndpoint(format!(
            "unsupported URL scheme {other:?} for Alpaca data endpoint"
        ))),
    }
}

/// Strictly validate an Alpaca Market Data API base URL against `data.alpaca.markets`.
pub fn validate_data_url(raw: &str, allow_loopback_http: bool) -> Result<String, AlpacaError> {
    let parsed = validate_data_url_parsed(raw, allow_loopback_http)?;
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_paper_vs_live_host_isolation() {
        assert!(
            validate_trading_url(ALPACA_PAPER_BASE_URL, AlpacaEnvironment::Paper, false).is_ok()
        );
        assert!(validate_trading_url(ALPACA_LIVE_BASE_URL, AlpacaEnvironment::Live, false).is_ok());

        // Cross-environment mismatches must fail closed
        assert!(
            validate_trading_url(ALPACA_LIVE_BASE_URL, AlpacaEnvironment::Paper, false).is_err()
        );
        assert!(
            validate_trading_url(ALPACA_PAPER_BASE_URL, AlpacaEnvironment::Live, false).is_err()
        );

        // Arbitrary host (SSRF) and trailing dot must fail closed
        assert!(
            validate_trading_url("https://evil.example.com", AlpacaEnvironment::Paper, false)
                .is_err()
        );
        assert!(validate_trading_url(
            "https://paper-api.alpaca.markets.evil.com",
            AlpacaEnvironment::Paper,
            false
        )
        .is_err());
        assert!(validate_trading_url(
            "https://paper-api.alpaca.markets.",
            AlpacaEnvironment::Paper,
            false
        )
        .is_err());

        // Loopback HTTP disallowed unless explicitly enabled
        assert!(
            validate_trading_url("http://127.0.0.1:8080", AlpacaEnvironment::Paper, false).is_err()
        );
        assert!(
            validate_trading_url("http://127.0.0.1:8080", AlpacaEnvironment::Paper, true).is_ok()
        );
        assert!(
            validate_trading_url("http://127.0.0.1:8080/live", AlpacaEnvironment::Paper, true)
                .is_err()
        );
        assert!(validate_trading_url(
            "http://127.0.0.1:8080/live/v2",
            AlpacaEnvironment::Paper,
            true
        )
        .is_err());
        assert!(
            validate_trading_url("http://127.0.0.1:8080/paper", AlpacaEnvironment::Live, true)
                .is_err()
        );
        assert!(validate_trading_url(
            "http://127.0.0.1:8080/paper/v2",
            AlpacaEnvironment::Live,
            true
        )
        .is_err());

        // Data host validation
        assert!(validate_data_url(ALPACA_DATA_BASE_URL, false).is_ok());
        assert!(validate_data_url("https://paper-api.alpaca.markets", false).is_err());
        assert!(validate_data_url("https://data.alpaca.markets.", false).is_err());
        assert!(validate_data_url("http://127.0.0.1:9000", true).is_ok());
        assert!(is_real_alpaca_host(ALPACA_PAPER_BASE_URL));
        assert!(is_real_alpaca_host(ALPACA_LIVE_BASE_URL));
        assert!(!is_real_alpaca_host("http://127.0.0.1:9000"));
    }

    #[test]
    fn enforces_credential_isolation_and_live_lock() {
        // Paper key rejected in live mode; live key rejected in paper mode
        assert!(AlpacaCredentials::new(AlpacaEnvironment::Paper, "AK_LIVE_123", "sec").is_err());
        assert!(AlpacaCredentials::new(AlpacaEnvironment::Live, "PK_PAPER_123", "sec").is_err());
        assert!(AlpacaCredentials::new(AlpacaEnvironment::Paper, "PK_PAPER_123", "sec").is_ok());
        assert!(AlpacaCredentials::new(AlpacaEnvironment::Live, "AK_LIVE_123", "sec").is_ok());

        // Debug redaction
        let creds =
            AlpacaCredentials::new(AlpacaEnvironment::Paper, "PK_SECRET_KEY", "SK_SECRET").unwrap();
        let dbg = format!("{creds:?}");
        assert!(!dbg.contains("PK_SECRET_KEY"));
        assert!(!dbg.contains("SK_SECRET"));

        // Live lock via env map
        let mut env_map = HashMap::new();
        env_map.insert("ALPACA_LIVE_API_KEY".to_string(), "AK_LIVE_1".to_string());
        env_map.insert(
            "ALPACA_LIVE_SECRET_KEY".to_string(),
            "SK_LIVE_1".to_string(),
        );
        assert!(matches!(
            AlpacaCredentials::from_env(AlpacaEnvironment::Live, Some(&env_map)),
            Err(AlpacaError::LiveExecutionLocked(_))
        ));

        env_map.insert(ALPACA_ALLOW_LIVE_TRADING_ENV.to_string(), "0".to_string());
        assert!(matches!(
            AlpacaCredentials::from_env(AlpacaEnvironment::Live, Some(&env_map)),
            Err(AlpacaError::LiveExecutionLocked(_))
        ));

        env_map.insert(ALPACA_ALLOW_LIVE_TRADING_ENV.to_string(), "1".to_string());
        let (live_creds, unlocked) =
            AlpacaCredentials::from_env(AlpacaEnvironment::Live, Some(&env_map)).unwrap();
        assert!(unlocked);
        assert_eq!(live_creds.api_key(), "AK_LIVE_1");

        // Config validate must re-check credential prefix against environment (cannot reuse PK in Live)
        let paper_creds =
            AlpacaCredentials::new(AlpacaEnvironment::Paper, "PK_PAPER_99", "SK_PAPER_99").unwrap();
        let bad_live_cfg =
            AlpacaClientConfig::for_environment(AlpacaEnvironment::Live, paper_creds, true);
        assert!(matches!(bad_live_cfg.validate(), Err(AlpacaError::Auth(_))));

        let bad_paper_cfg =
            AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, live_creds, false);
        assert!(matches!(
            bad_paper_cfg.validate(),
            Err(AlpacaError::Auth(_))
        ));
    }
}
