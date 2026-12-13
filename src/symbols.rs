//! OCC option symbology codec, US share-class ticker normalization, and URL encoding helpers.
//!
//! Available in both native (`http`) and WASM (`--no-default-features`) builds.

use crate::error::AlpacaError;
use crate::models::AssetClass;
use chrono::NaiveDate;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};

const RFC3986_UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Maximum length of an Alpaca `client_order_id`.
pub const MAX_CLIENT_ORDER_ID_LEN: usize = 128;

/// Parsed components of a canonical OCC option symbol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParsedOccOption {
    /// Underlying ticker with dot-separated classes normalized to hyphen (e.g. `BRK-B`).
    pub symbol: String,
    /// Raw underlying root as it appeared in the OCC symbol (e.g. `BRK.B`, `BRKB`, `NVDA`).
    pub raw_root: String,
    /// Expiration date in `YYYY-MM-DD` ISO format.
    pub expiration: String,
    /// `"CALL"` or `"PUT"`.
    pub option_type: String,
    /// Positive strike price in USD.
    pub strike: f64,
    /// Strike price in exact integer thousandths of a dollar (OCC mills).
    pub strike_mills: u64,
    /// Uppercase canonical OCC symbol (e.g. `NVDA261218C00140000`).
    pub broker_symbol: String,
}

fn split_occ_parts(clean: &str) -> Option<(&str, &str, u8, &str)> {
    // 1..=6 char root + 6-digit YYMMDD + C/P + 8-digit strike mills = 16..=21 ASCII bytes.
    if !clean.is_ascii() || clean.len() < 16 || clean.len() > 21 {
        return None;
    }
    let suffix_start = clean.len() - 15;
    let root = &clean[..suffix_start];
    if root.is_empty()
        || root.len() > 6
        || !root
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let suffix = &clean[suffix_start..];
    let yymmdd = &suffix[0..6];
    let cp = suffix.as_bytes()[6];
    let strike_mills = &suffix[7..15];
    if !yymmdd.bytes().all(|b| b.is_ascii_digit())
        || !matches!(cp, b'C' | b'P')
        || !strike_mills.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((root, yymmdd, cp, strike_mills))
}

/// Return `true` when `symbol` matches canonical OCC option symbology (`<root><YYMMDD><C|P><8-digit strike>`).
pub fn is_occ_option_symbol(symbol: &str) -> bool {
    let clean = symbol.trim().to_ascii_uppercase();
    split_occ_parts(&clean).is_some()
}

/// Parse a canonical OCC option symbol into structured components, validating calendar date
/// and positive strike price.
pub fn parse_occ_option_symbol(occ_symbol: &str) -> Result<ParsedOccOption, AlpacaError> {
    let clean = occ_symbol.trim().to_ascii_uppercase();
    let (root, yymmdd, cp, strike_mills_str) = split_occ_parts(&clean).ok_or_else(|| {
        AlpacaError::Parse(format!("Invalid Alpaca OCC option symbol: {occ_symbol:?}"))
    })?;

    let yy: i32 = yymmdd[0..2]
        .parse()
        .map_err(|e| AlpacaError::Parse(format!("Invalid OCC year: {e}")))?;
    let mm: u32 = yymmdd[2..4]
        .parse()
        .map_err(|e| AlpacaError::Parse(format!("Invalid OCC month: {e}")))?;
    let dd: u32 = yymmdd[4..6]
        .parse()
        .map_err(|e| AlpacaError::Parse(format!("Invalid OCC day: {e}")))?;
    let exp_date = NaiveDate::from_ymd_opt(2000 + yy, mm, dd).ok_or_else(|| {
        AlpacaError::Parse(format!("Invalid OCC calendar date in {occ_symbol:?}"))
    })?;
    let strike_mills: u64 = strike_mills_str
        .parse()
        .map_err(|e| AlpacaError::Parse(format!("Invalid OCC strike: {e}")))?;
    if strike_mills == 0 {
        return Err(AlpacaError::Parse(format!(
            "Zero strike in OCC symbol {occ_symbol:?}"
        )));
    }
    let strike = (strike_mills as f64) / 1000.0;
    let option_type = if cp == b'C' { "CALL" } else { "PUT" }.to_string();
    let symbol = root.replace('.', "-");
    let expiration = exp_date.format("%Y-%m-%d").to_string();
    Ok(ParsedOccOption {
        symbol,
        raw_root: root.to_string(),
        expiration,
        option_type,
        strike,
        strike_mills,
        broker_symbol: clean,
    })
}

fn format_occ_inner(
    symbol: &str,
    expiration_iso: &str,
    option_type: &str,
    strike_f64: f64,
    compact_root: bool,
) -> Result<String, AlpacaError> {
    let upper = symbol.trim().to_ascii_uppercase();
    let root = if compact_root {
        upper.replace(['-', '.'], "")
    } else {
        upper.replace('-', ".")
    };
    if root.is_empty()
        || root.len() > 6
        || !root
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || (!compact_root && b == b'.'))
    {
        return Err(AlpacaError::Parse(format!(
            "Unsupported underlying root symbol for OCC: {symbol:?}"
        )));
    }
    let exp_trimmed = expiration_iso.trim();
    let exp_prefix = exp_trimmed.get(0..10).unwrap_or(exp_trimmed);
    let exp_date = NaiveDate::parse_from_str(exp_prefix, "%Y-%m-%d").map_err(|e| {
        AlpacaError::Parse(format!("Invalid option expiration {expiration_iso:?}: {e}"))
    })?;
    let cp = match option_type.trim().to_ascii_uppercase().as_str() {
        "C" | "CALL" => 'C',
        "P" | "PUT" => 'P',
        other => {
            return Err(AlpacaError::Parse(format!(
                "Unsupported option_type for OCC: {other:?}"
            )));
        }
    };
    if !strike_f64.is_finite() || strike_f64 <= 0.0 {
        return Err(AlpacaError::Parse(format!(
            "Positive finite strike required for OCC (got {strike_f64})"
        )));
    }
    let strike_mills = (strike_f64 * 1000.0).round() as i64;
    if strike_mills <= 0 || strike_mills > 99_999_999 {
        return Err(AlpacaError::Parse(format!(
            "Strike out of OCC representable range: {strike_f64}"
        )));
    }
    Ok(format!(
        "{root}{}{cp}{strike_mills:08}",
        exp_date.format("%y%m%d")
    ))
}

/// Format option contract attributes into a canonical Alpaca OCC option symbol
/// (hyphenated share classes map to dots, e.g. `BRK-B` -> `BRK.B261218C00450000`).
pub fn format_occ_option_symbol(
    symbol: &str,
    expiration_iso: &str,
    option_type: &str,
    strike_f64: f64,
) -> Result<String, AlpacaError> {
    format_occ_inner(symbol, expiration_iso, option_type, strike_f64, false)
}

/// Format option contract attributes into a compact-root OCC option symbol suitable for
/// Alpaca Trading v2 wire payloads (`BRK-B` / `BRK.B` -> `BRKB261218C00450000`).
pub fn format_occ_option_symbol_compact(
    symbol: &str,
    expiration_iso: &str,
    option_type: &str,
    strike_f64: f64,
) -> Result<String, AlpacaError> {
    format_occ_inner(symbol, expiration_iso, option_type, strike_f64, true)
}

/// Convert canonical US hyphenated share-class tickers (`BRK-B` -> `BRK.B`, `BF-B` -> `BF.B`)
/// into Alpaca's dotted wire format.
pub fn normalize_equity_symbol_for_alpaca(raw: &str) -> String {
    let sym = raw.trim().to_ascii_uppercase();
    if let Some((stem, suffix)) = sym.split_once('-') {
        if (1..=5).contains(&stem.len())
            && stem.bytes().all(|b| b.is_ascii_uppercase())
            && suffix.len() == 1
            && suffix.as_bytes()[0].is_ascii_uppercase()
        {
            return format!("{stem}.{suffix}");
        }
    }
    sym
}

/// Canonicalize US dotted share-class tickers returned by Alpaca (`BRK.B` -> `BRK-B`, `BF.B` -> `BF-B`)
/// back into hyphenated format while preserving foreign exchange suffixes (`.L`, `.T`, `.V`, `.F`, `.S`).
pub fn canonicalize_equity_symbol_from_alpaca(raw: &str) -> String {
    let sym = raw.trim().to_ascii_uppercase();
    if let Some((stem, suffix)) = sym.split_once('.') {
        if (1..=5).contains(&stem.len())
            && stem.bytes().all(|b| b.is_ascii_uppercase())
            && suffix.len() == 1
            && suffix.as_bytes()[0].is_ascii_uppercase()
            && !matches!(suffix, "L" | "T" | "V" | "F" | "S")
        {
            return format!("{stem}-{suffix}");
        }
    }
    sym
}

/// Normalize an equity or OCC option symbol for Alpaca's Trading API v2 wire format:
/// - US share-class equities (`BRK-B`, `BF-B`) -> dotted (`BRK.B`, `BF.B`).
/// - Dotted OCC options (`BRK.B261218C00450000`) -> compact uppercase (`BRKB261218C00450000`).
pub fn to_alpaca_wire_symbol(symbol: &str, asset_class: Option<&AssetClass>) -> String {
    let clean = symbol.trim().to_ascii_uppercase();
    if matches!(asset_class, Some(AssetClass::UsOption)) || is_occ_option_symbol(&clean) {
        if let Ok(parsed) = parse_occ_option_symbol(&clean) {
            if parsed.raw_root.contains('.') || parsed.raw_root.contains('-') {
                if let Ok(compact) = format_occ_option_symbol_compact(
                    &parsed.symbol,
                    &parsed.expiration,
                    &parsed.option_type,
                    parsed.strike,
                ) {
                    return compact;
                }
            }
        }
        return clean;
    }
    normalize_equity_symbol_for_alpaca(&clean)
}

/// RFC 3986 percent-encode an Alpaca query parameter value.
pub fn encode_query_component(raw: &str) -> String {
    utf8_percent_encode(raw, RFC3986_UNRESERVED).to_string()
}

/// Validate and percent-encode a single Alpaca URL path segment, blocking traversal/injection.
pub fn encode_path_segment(raw: &str, label: &str) -> Result<String, AlpacaError> {
    if raw.chars().any(char::is_control) {
        return Err(AlpacaError::Validation(format!(
            "invalid {label} path segment: {raw:?}"
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains("..")
    {
        return Err(AlpacaError::Validation(format!(
            "invalid {label} path segment: {raw:?}"
        )));
    }
    Ok(utf8_percent_encode(trimmed, RFC3986_UNRESERVED).to_string())
}

/// Validate an Alpaca `client_order_id` (non-empty after trim, `<= 128` chars, no control chars).
pub fn validate_client_order_id(raw: &str) -> Result<String, AlpacaError> {
    if raw.chars().any(char::is_control) {
        return Err(AlpacaError::Validation(
            "client_order_id must not contain control characters".to_string(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AlpacaError::Validation(
            "client_order_id must not be empty or whitespace".to_string(),
        ));
    }
    if trimmed.len() > MAX_CLIENT_ORDER_ID_LEN {
        return Err(AlpacaError::Validation(format!(
            "client_order_id exceeds {MAX_CLIENT_ORDER_ID_LEN} characters (got {})",
            trimmed.len()
        )));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occ_parse_and_format_round_trip() {
        assert!(is_occ_option_symbol("NVDA261218C00140000"));
        assert!(is_occ_option_symbol("BRK.B261218P00450500"));
        assert!(!is_occ_option_symbol("AAPL"));
        assert!(!is_occ_option_symbol("BRK-B"));

        let parsed = parse_occ_option_symbol("  nvda261218c00140500 ").unwrap();
        assert_eq!(parsed.symbol, "NVDA");
        assert_eq!(parsed.raw_root, "NVDA");
        assert_eq!(parsed.expiration, "2026-12-18");
        assert_eq!(parsed.option_type, "CALL");
        assert!((parsed.strike - 140.5).abs() < 1e-9);
        assert_eq!(parsed.strike_mills, 140_500);
        assert_eq!(parsed.broker_symbol, "NVDA261218C00140500");

        let brk = parse_occ_option_symbol("BRK.B261218P00450000").unwrap();
        assert_eq!(brk.symbol, "BRK-B");
        assert_eq!(brk.raw_root, "BRK.B");
        assert_eq!(brk.option_type, "PUT");
        assert_eq!(brk.strike_mills, 450_000);

        // Invalid calendar date (Feb 30), zero strike, bad option type, and out-of-range strike fail closed
        assert!(parse_occ_option_symbol("NVDA260230C00140000").is_err());
        assert!(parse_occ_option_symbol("NVDA261218C00000000").is_err());
        assert!(format_occ_option_symbol("NVDA", "2026-12-18", "STRADDLE", 140.0).is_err());
        assert!(format_occ_option_symbol("NVDA", "2026-12-18", "CALL", 0.0).is_err());
        assert!(format_occ_option_symbol("NVDA", "2026-12-18", "CALL", f64::NAN).is_err());
        assert!(format_occ_option_symbol("NVDA", "2026-12-18", "CALL", 1_000_000.0).is_err());
        assert!(format_occ_option_symbol("TOOLONGSYM", "2026-12-18", "CALL", 10.0).is_err());

        // Format dotted & compact
        assert_eq!(
            format_occ_option_symbol("BRK-B", "2026-12-18", "call", 450.0).unwrap(),
            "BRK.B261218C00450000"
        );
        assert_eq!(
            format_occ_option_symbol_compact("BRK-B", "2026-12-18", "call", 450.0).unwrap(),
            "BRKB261218C00450000"
        );
        assert_eq!(
            to_alpaca_wire_symbol("BRK.B261218C00450000", Some(&AssetClass::UsOption)),
            "BRKB261218C00450000"
        );
        assert_eq!(
            to_alpaca_wire_symbol("BRK-B", Some(&AssetClass::UsEquity)),
            "BRK.B"
        );
    }

    #[test]
    fn share_class_normalization_preserves_foreign_suffixes() {
        assert_eq!(normalize_equity_symbol_for_alpaca("brk-b"), "BRK.B");
        assert_eq!(normalize_equity_symbol_for_alpaca("BF-B"), "BF.B");
        assert_eq!(canonicalize_equity_symbol_from_alpaca("BRK.B"), "BRK-B");
        assert_eq!(canonicalize_equity_symbol_from_alpaca("VOD.L"), "VOD.L");
        assert_eq!(canonicalize_equity_symbol_from_alpaca("SHOP.T"), "SHOP.T");
        assert_eq!(canonicalize_equity_symbol_from_alpaca("FOO.V"), "FOO.V");
        assert_eq!(canonicalize_equity_symbol_from_alpaca("BAR.F"), "BAR.F");
        assert_eq!(canonicalize_equity_symbol_from_alpaca("BAZ.S"), "BAZ.S");
    }

    #[test]
    fn path_segment_and_client_order_id_validation() {
        assert!(encode_path_segment(".", "order_id").is_err());
        assert!(encode_path_segment(" . ", "order_id").is_err());
        assert!(encode_path_segment("..", "order_id").is_err());
        assert!(encode_path_segment("../account", "order_id").is_err());
        assert!(encode_path_segment("a?b=1", "order_id").is_err());
        assert!(encode_path_segment("a#frag", "order_id").is_err());
        assert!(encode_path_segment("bad\x00seg", "order_id").is_err());
        assert_eq!(encode_path_segment("BRK.B", "symbol").unwrap(), "BRK.B");
        assert_eq!(encode_query_component("a b/c"), "a%20b%2Fc");

        assert!(validate_client_order_id("   ").is_err());
        assert!(validate_client_order_id(&"x".repeat(MAX_CLIENT_ORDER_ID_LEN + 1)).is_err());
        assert!(validate_client_order_id("bad\nid").is_err());
        assert_eq!(validate_client_order_id("  cid-1  ").unwrap(), "cid-1");
    }
}
