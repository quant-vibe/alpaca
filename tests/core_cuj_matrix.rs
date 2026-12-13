//! Zero-mock core CUJ test matrix covering pure-Rust deterministic safety invariants.
//!
//! Compiles and runs under both default (`http`) and `--no-default-features` (WASM-safe) builds.

use alpaca_markets::{
    canonicalize_equity_symbol_from_alpaca, canonicalize_replace_order_request,
    canonicalize_standard_order_request, encode_path_segment, encode_query_component,
    format_occ_option_symbol, normalize_equity_symbol_for_alpaca, parse_occ_option_symbol,
    parse_retry_after_secs, redact_secrets, sanitize_error_body, to_alpaca_wire_symbol,
    validate_client_order_id, validate_data_url, validate_prediction_price_usd,
    validate_prediction_quote_bounds, validate_trading_url, Account, AlpacaClientConfig,
    AlpacaCredentials, AlpacaEnvironment, AlpacaError, Bar, Clock, CreateOrderRequest,
    EventContract, FillActivity, Order, OrderSide, OrderType, PositionIntent, Quote,
    ReplaceOrderRequest, StopLossSpec, TakeProfitSpec, TimeInForce, Trade, ALPACA_DATA_BASE_URL,
    ALPACA_LIVE_BASE_URL, ALPACA_PAPER_BASE_URL, MAX_CLIENT_ORDER_ID_LEN, MAX_ERROR_BODY_CHARS,
};
use chrono::{DateTime, TimeZone, Utc};
use std::collections::HashMap;
use std::time::Duration;

#[test]
fn cuj_order_serialization_wire_schema() {
    // 1. Equity bracket order wire JSON matches Alpaca Trading API v2 schema
    let bracket =
        CreateOrderRequest::equity_limit("NVDA", "10", OrderSide::Buy, "140.50", TimeInForce::Day)
            .with_client_order_id("cid-wire-1")
            .with_bracket(
                TakeProfitSpec {
                    limit_price: "155.00".to_string(),
                },
                StopLossSpec {
                    stop_price: "130.00".to_string(),
                    limit_price: Some("129.50".to_string()),
                },
            );
    let norm = canonicalize_standard_order_request(&bracket).expect("valid bracket");
    let json = serde_json::to_value(&norm).expect("serialize bracket");
    assert_eq!(json["symbol"], "NVDA");
    assert_eq!(json["qty"], "10");
    assert_eq!(json["side"], "buy");
    assert_eq!(json["type"], "limit");
    assert_eq!(json["time_in_force"], "day");
    assert_eq!(json["limit_price"], "140.50");
    assert_eq!(json["order_class"], "bracket");
    assert_eq!(json["take_profit"]["limit_price"], "155.00");
    assert_eq!(json["stop_loss"]["stop_price"], "130.00");
    assert_eq!(json["stop_loss"]["limit_price"], "129.50");
    assert_eq!(json["client_order_id"], "cid-wire-1");
    assert!(json.get("notional").is_none());
    assert!(json.get("prediction_market").is_none());

    // 2. Option limit order serializes position_intent and omits unused fields
    let opt = CreateOrderRequest::option_limit(
        "NVDA261218C00140000",
        3,
        OrderSide::Buy,
        PositionIntent::BuyToOpen,
        "4.75",
    );
    let opt_json = serde_json::to_value(&opt).expect("serialize option");
    assert_eq!(opt_json["position_intent"], "buy_to_open");
    assert_eq!(opt_json["extended_hours"], false);
    assert!(opt_json.get("stop_price").is_none());

    // 3. Prediction limit order never leaks client-side `prediction_market` boolean onto the wire
    let pred = CreateOrderRequest::prediction_limit(
        "KXFED-26DEC-T4.25.Y",
        5,
        OrderSide::Buy,
        "0.55",
        TimeInForce::Gtc,
    );
    let pred_json = serde_json::to_value(&pred).expect("serialize prediction");
    assert!(pred_json.get("prediction_market").is_none());
    assert_eq!(pred_json["limit_price"], "0.55");

    // 4. ReplaceOrderRequest omits None fields so PATCH only mutates specified fields
    let rep = canonicalize_replace_order_request(&ReplaceOrderRequest {
        limit_price: Some(" 142.00 ".to_string()),
        ..Default::default()
    })
    .expect("valid partial replace");
    let rep_json = serde_json::to_value(&rep).expect("serialize replace");
    assert_eq!(rep_json, serde_json::json!({"limit_price": "142.00"}));
}

#[test]
fn cuj_decimal_precision_and_non_finite_rejection() {
    let base_order = |qty: &str| CreateOrderRequest {
        symbol: "AAPL".to_string(),
        qty: Some(qty.to_string()),
        notional: None,
        side: OrderSide::Buy,
        order_type: OrderType::Market,
        time_in_force: TimeInForce::Day,
        limit_price: None,
        stop_price: None,
        trail_price: None,
        trail_percent: None,
        extended_hours: None,
        client_order_id: None,
        order_class: None,
        take_profit: None,
        stop_loss: None,
        position_intent: None,
        prediction_market: false,
    };

    // Regression: trailing dot ("10."), leading dot (".5"), NaN, Infinity, -0, scientific notation,
    // overflow/underflow must all fail closed.
    let overflow_str = "9".repeat(400);
    let underflow_str = format!("0.{}1", "0".repeat(400));
    for bad in [
        "",
        "   ",
        "0",
        "0.0",
        "-0",
        "-0.0",
        "-1",
        "+5",
        "10.",
        ".5",
        ".",
        "1..2",
        "1.2.3",
        "1e5",
        "1E-2",
        "1_000",
        "NaN",
        "nan",
        "Infinity",
        "-Infinity",
        "inf",
        "-inf",
        overflow_str.as_str(),
        underflow_str.as_str(),
    ] {
        assert!(
            canonicalize_standard_order_request(&base_order(bad)).is_err(),
            "expected malformed/non-finite qty {bad:?} to fail"
        );
    }

    // Regression: "10." must never pass as integral on option orders or extended-hours orders
    let mut opt_trailing_dot = base_order("10.");
    opt_trailing_dot.symbol = "NVDA261218C00140000".to_string();
    assert!(canonicalize_standard_order_request(&opt_trailing_dot).is_err());

    let mut ext_trailing_dot =
        CreateOrderRequest::equity_limit("AAPL", "10.", OrderSide::Buy, "190.00", TimeInForce::Day);
    ext_trailing_dot.extended_hours = Some(true);
    assert!(canonicalize_standard_order_request(&ext_trailing_dot).is_err());

    // Exact decimal string preservation (no float round-trip drift)
    let precise = CreateOrderRequest::equity_limit(
        "AAPL",
        "0.123456789",
        OrderSide::Buy,
        "199.9999",
        TimeInForce::Day,
    );
    let norm = canonicalize_standard_order_request(&precise).expect("precise decimal accepted");
    assert_eq!(norm.qty.as_deref(), Some("0.123456789"));
    assert_eq!(norm.limit_price.as_deref(), Some("199.9999"));

    // Prediction contract fixed-point cent bounds ($0.01..=$0.99, no sub-cent drift)
    assert_eq!(validate_prediction_price_usd("0.01").unwrap(), 1);
    assert_eq!(validate_prediction_price_usd("0.99").unwrap(), 99);
    assert_eq!(validate_prediction_price_usd("0.5500").unwrap(), 55);
    for bad_pred in [
        "0.00", "1.00", "0.505", "NaN", "Infinity", "-0.50", "+0.50", "1e-1",
    ] {
        assert!(
            validate_prediction_price_usd(bad_pred).is_err(),
            "prediction price {bad_pred:?} should fail"
        );
    }
    assert!(validate_prediction_quote_bounds(f64::NAN, 0.55, "KX.Y").is_err());
    assert!(validate_prediction_quote_bounds(0.50, f64::INFINITY, "KX.Y").is_err());
    assert!(validate_prediction_quote_bounds(0.60, 0.55, "KX.Y").is_err());

    // Market data JSON deserializers reject string NaN/Infinity and overflow without silent coercion
    assert!(serde_json::from_str::<Quote>(
        r#"{"t":"2026-12-01T15:00:00Z","bp":"NaN","ap":"100.00"}"#
    )
    .is_err());
    assert!(serde_json::from_str::<Quote>(
        r#"{"t":"2026-12-01T15:00:00Z","bp":"100.00","ap":"Infinity"}"#
    )
    .is_err());
    assert!(serde_json::from_str::<Bar>(
        r#"{"t":"2026-12-01T15:00:00Z","o":"100","h":"101","l":"99","c":"inf"}"#
    )
    .is_err());
    assert!(serde_json::from_str::<Trade>(r#"{"t":"2026-12-01T15:00:00Z","p":1e309}"#).is_err());
}

#[test]
fn cuj_paper_live_isolation_and_ssrf_url_validation() {
    // Missing credentials fail closed
    let empty_env = HashMap::new();
    assert!(matches!(
        AlpacaCredentials::from_env(AlpacaEnvironment::Paper, Some(&empty_env)),
        Err(AlpacaError::Auth(_))
    ));
    let mut partial_env = HashMap::new();
    partial_env.insert(
        "ALPACA_PAPER_API_KEY".to_string(),
        "PK_ONLY_KEY".to_string(),
    );
    assert!(matches!(
        AlpacaCredentials::from_env(AlpacaEnvironment::Paper, Some(&partial_env)),
        Err(AlpacaError::Auth(_))
    ));

    // Live unlock guard requires exact "1" (rejects missing, "0", "true", "yes")
    let mut live_env = HashMap::new();
    live_env.insert("ALPACA_LIVE_API_KEY".to_string(), "AK_LIVE_KEY".to_string());
    live_env.insert(
        "ALPACA_LIVE_SECRET_KEY".to_string(),
        "SK_LIVE_SEC".to_string(),
    );
    for locked_val in ["", "0", "true", "TRUE", "yes"] {
        live_env.insert(
            "ALPACA_ALLOW_LIVE_TRADING".to_string(),
            locked_val.to_string(),
        );
        assert!(
            matches!(
                AlpacaCredentials::from_env(AlpacaEnvironment::Live, Some(&live_env)),
                Err(AlpacaError::LiveExecutionLocked(_))
            ),
            "expected live lock for ALPACA_ALLOW_LIVE_TRADING={locked_val:?}"
        );
    }

    // Strict SSRF, scheme, port, userinfo, query, fragment, path-prefix, and env isolation
    for bad_trading in [
        ALPACA_LIVE_BASE_URL,
        "https://evil.example.com",
        "https://paper-api.alpaca.markets.attacker.example",
        "https://paper-api.alpaca.markets.",
        "https://paper-api.alpaca.markets:8443",
        "https://paper-api.alpaca.markets/v2",
        "https://user:pass@paper-api.alpaca.markets",
        "https://paper-api.alpaca.markets?foo=bar",
        "https://paper-api.alpaca.markets#frag",
        "http://paper-api.alpaca.markets",
        "ftp://paper-api.alpaca.markets",
        "http://127.0.0.1:8080",
        "http://[::1]:8080",
        "http://localhost:8080",
    ] {
        assert!(
            validate_trading_url(bad_trading, AlpacaEnvironment::Paper, false).is_err(),
            "expected trading URL {bad_trading:?} to be rejected in Paper mode"
        );
    }

    // Loopback IPv4, IPv6, and localhost allowed only when explicitly enabled, with /live vs /paper guard
    assert!(validate_trading_url("http://127.0.0.1:8080", AlpacaEnvironment::Paper, true).is_ok());
    assert!(validate_trading_url("http://[::1]:8080", AlpacaEnvironment::Paper, true).is_ok());
    assert!(validate_trading_url("http://localhost:8080", AlpacaEnvironment::Paper, true).is_ok());
    assert!(
        validate_trading_url("http://127.0.0.1:8080/live", AlpacaEnvironment::Paper, true).is_err()
    );
    assert!(
        validate_trading_url("http://127.0.0.1:8080/paper", AlpacaEnvironment::Live, true).is_err()
    );
    assert!(
        validate_trading_url("http://169.254.169.254", AlpacaEnvironment::Paper, true).is_err()
    );

    // Data URL SSRF & host checks
    assert!(validate_data_url(ALPACA_DATA_BASE_URL, false).is_ok());
    assert!(validate_data_url("https://data.alpaca.markets:8443", false).is_err());
    assert!(validate_data_url("https://data.alpaca.markets/v2", false).is_err());
    assert!(validate_data_url("https://u:p@data.alpaca.markets", false).is_err());
    assert!(validate_data_url("http://169.254.169.254", true).is_err());

    // Non-zero timeout validation
    let creds = AlpacaCredentials::new(AlpacaEnvironment::Paper, "PK_T1", "SK_T1").unwrap();
    let mut cfg = AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, creds, false);
    cfg.request_timeout = Duration::ZERO;
    assert!(matches!(cfg.validate(), Err(AlpacaError::Validation(_))));

    // Account::verify_health blocks suspended/inactive/cross-env accounts fail-closed
    let mut acct: Account = serde_json::from_str(
        r#"{"id":"a1","account_number":"PA100","status":"ACTIVE","cash":"100","buying_power":"100","equity":"100"}"#,
    )
    .unwrap();
    assert!(acct
        .verify_health(AlpacaEnvironment::Paper, ALPACA_PAPER_BASE_URL)
        .is_ok());
    acct.trading_blocked = true;
    assert!(matches!(
        acct.verify_health(AlpacaEnvironment::Paper, ALPACA_PAPER_BASE_URL),
        Err(AlpacaError::Auth(_))
    ));
    acct.trading_blocked = false;
    acct.status = "ONBOARDING".to_string();
    assert!(matches!(
        acct.verify_health(AlpacaEnvironment::Paper, ALPACA_PAPER_BASE_URL),
        Err(AlpacaError::Auth(_))
    ));
}

#[test]
fn cuj_symbol_and_path_encoding_blocks_traversal_and_control_chars() {
    // Path traversal, query/fragment injection, and leading/trailing control chars all fail closed
    for bad_seg in [
        "",
        "   ",
        ".",
        "..",
        "../account",
        "a/b",
        "a\\b",
        "AAPL?x=1",
        "AAPL#frag",
        "AAPL\r\n",
        "\nAAPL",
        "ord-1\t",
        "AAPL\x00",
    ] {
        assert!(
            encode_path_segment(bad_seg, "symbol").is_err(),
            "expected path segment {bad_seg:?} to fail closed"
        );
    }

    // Percent-encoded traversal is safely double-encoded (`%` -> `%25`), never decoded to `..` or `/`
    assert_eq!(
        encode_path_segment("%2e%2e", "symbol").unwrap(),
        "%252e%252e"
    );
    assert_eq!(encode_path_segment("%2f", "symbol").unwrap(), "%252f");
    assert_eq!(
        encode_query_component("BRK.B,AAPL&evil=1"),
        "BRK.B%2CAAPL%26evil%3D1"
    );

    // client_order_id rejects boundary control chars and >128 length while trimming plain spaces
    assert_eq!(
        validate_client_order_id("  cid-ok-1  ").unwrap(),
        "cid-ok-1"
    );
    assert!(validate_client_order_id(&"a".repeat(MAX_CLIENT_ORDER_ID_LEN)).is_ok());
    assert!(validate_client_order_id(&"a".repeat(MAX_CLIENT_ORDER_ID_LEN + 1)).is_err());
    for bad_cid in ["", "   ", "cid\r\n", "\ncid", "cid\t1", "cid\x00"] {
        assert!(
            validate_client_order_id(bad_cid).is_err(),
            "expected client_order_id {bad_cid:?} to fail"
        );
    }

    // US share-class normalization vs foreign exchange suffix preservation
    assert_eq!(normalize_equity_symbol_for_alpaca("brk-b"), "BRK.B");
    assert_eq!(canonicalize_equity_symbol_from_alpaca("BRK.B"), "BRK-B");
    assert_eq!(canonicalize_equity_symbol_from_alpaca("VOD.L"), "VOD.L");
    assert_eq!(canonicalize_equity_symbol_from_alpaca("7203.T"), "7203.T");
    assert_eq!(to_alpaca_wire_symbol("BF-B", None), "BF.B");

    // OCC option symbol precision & bounds
    let occ = format_occ_option_symbol("NVDA", "2026-12-18", "CALL", 142.5).unwrap();
    assert_eq!(occ, "NVDA261218C00142500");
    let parsed = parse_occ_option_symbol(&occ).unwrap();
    assert_eq!(parsed.symbol, "NVDA");
    assert_eq!(parsed.expiration, "2026-12-18");
    assert!((parsed.strike - 142.5).abs() < 1e-9);
    assert!(format_occ_option_symbol("NVDA", "2026-12-18", "CALL", f64::NAN).is_err());
    assert!(format_occ_option_symbol("NVDA", "2026-12-18", "CALL", 0.0).is_err());
    assert!(format_occ_option_symbol("NVDA", "2026-12-18", "CALL", 100_000.0).is_err());
}

#[test]
fn cuj_retry_after_numeric_and_http_date_parsing() {
    let now = Utc.with_ymd_and_hms(2026, 10, 21, 7, 27, 15).unwrap();
    assert_eq!(parse_retry_after_secs("0", now), Some(0));
    assert_eq!(parse_retry_after_secs(" 120 ", now), Some(120));
    assert_eq!(
        parse_retry_after_secs("Wed, 21 Oct 2026 07:28:00 GMT", now),
        Some(45)
    );
    // Past HTTP-date clamps safely to 0
    assert_eq!(
        parse_retry_after_secs("Wed, 21 Oct 2026 07:20:00 GMT", now),
        Some(0)
    );
    // Negative, empty, and malformed values return None
    assert_eq!(parse_retry_after_secs("-5", now), None);
    assert_eq!(parse_retry_after_secs("", now), None);
    assert_eq!(parse_retry_after_secs("not-a-date", now), None);
}

#[test]
fn cuj_dst_and_rfc3339_timestamp_parsing() {
    // US Spring-Forward (2026-03-08): 01:30 EST (-05:00) -> 03:30 EDT (-04:00) is exactly 1 hour
    let pre_spring: Bar = serde_json::from_str(
        r#"{"t":"2026-03-08T01:30:00-05:00","o":100.0,"h":101.0,"l":99.0,"c":100.5,"v":10}"#,
    )
    .expect("pre-spring bar");
    let post_spring: Bar = serde_json::from_str(
        r#"{"t":"2026-03-08T03:30:00-04:00","o":100.5,"h":102.0,"l":100.0,"c":101.5,"v":20}"#,
    )
    .expect("post-spring bar");
    assert_eq!(
        (post_spring.timestamp - pre_spring.timestamp).num_seconds(),
        3600
    );

    // US Fall-Back (2026-11-01): ambiguous local 01:30 (-04:00 EDT vs -05:00 EST) must remain distinct UTC instants
    let fall_edt: Order = serde_json::from_str(
        r#"{"id":"o1","symbol":"SPY","type":"limit","side":"buy","time_in_force":"day","status":"filled","created_at":"2026-11-01T01:30:00-04:00","filled_at":"2026-11-01T01:30:00.123456-05:00"}"#,
    )
    .expect("fall-back order");
    let created = fall_edt.created_at.expect("created_at");
    let filled = fall_edt.filled_at.expect("filled_at");
    assert_eq!((filled - created).num_seconds(), 3600);
    assert_eq!(
        created,
        DateTime::parse_from_rfc3339("2026-11-01T05:30:00Z")
            .unwrap()
            .with_timezone(&Utc)
    );

    // EventContract, Clock, and FillActivity preserve RFC 3339 offset timestamps cleanly
    let ev: EventContract = serde_json::from_str(
        r#"{"symbol":"KXFED.Y","close_time":"2026-11-01T01:30:00-04:00","expiration_time":"2026-11-01T01:30:00-05:00"}"#,
    )
    .expect("event contract");
    assert_eq!(
        (ev.expiration_time.unwrap() - ev.close_time.unwrap()).num_seconds(),
        3600
    );
    let clock: Clock = serde_json::from_str(
        r#"{"timestamp":"2026-11-01T09:30:00-05:00","is_open":false,"next_open":"2026-11-02T09:30:00-05:00","next_close":"2026-11-02T16:00:00-05:00"}"#,
    )
    .expect("clock");
    assert!(DateTime::parse_from_rfc3339(&clock.timestamp).is_ok());
    let fill: FillActivity = serde_json::from_str(
        r#"{"id":"f1","order_id":"o1","symbol":"SPY","side":"buy","qty":"1","price":"500.00","transaction_time":"2026-03-08T03:30:00-04:00"}"#,
    )
    .expect("fill");
    assert!(DateTime::parse_from_rfc3339(&fill.transaction_time).is_ok());
}

#[test]
fn cuj_secret_redaction_and_debug_safety() {
    let key = "PK_TEST_KEY_111111";
    let sec = "SK_TEST_SECRET_222222";
    let creds = AlpacaCredentials::new(AlpacaEnvironment::Paper, key, sec).unwrap();
    let cfg = AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, creds, false);

    let cfg_dbg = format!("{cfg:?}");
    assert!(!cfg_dbg.contains(key));
    assert!(!cfg_dbg.contains(sec));
    assert!(cfg_dbg.contains("[REDACTED]"));

    let raw = format!(
        "APCA-API-KEY-ID: {key} APCA-API-SECRET-KEY: {sec} https://u:pw@api.example.com/v2?token=tok_secret_99"
    );
    let clean = redact_secrets(&raw, &[key, sec]);
    assert!(!clean.contains(key));
    assert!(!clean.contains(sec));
    assert!(!clean.contains("u:pw"));
    assert!(!clean.contains("tok_secret_99"));

    let huge = format!("{key} {}", "z".repeat(MAX_ERROR_BODY_CHARS + 200));
    let preview = sanitize_error_body(&huge, &[key, sec]);
    assert!(!preview.contains(key));
    assert!(preview.ends_with("..."));
    assert!(preview.chars().count() <= MAX_ERROR_BODY_CHARS + 3);
}
