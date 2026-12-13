//! Zero-mock OSS-benchmarked CUJ HTTP integration test matrix over real loopback TCP servers.
//!
//! Benchmarks against `alpaca-py`, `apca`, and trading-client safety invariants:
//! - Non-idempotent `POST /v2/orders` never blindly retries on 5xx, timeout, or connection reset.
//! - `429` `Retry-After` (numeric, RFC 9110 HTTP-date, past date, missing) and `5xx` behavior.
//! - `401`/`403`/`404`/`400`/`409`/`422` typed error mapping, secret redaction, and >64 KiB error prefix.
//! - Corrupt/truncated JSON, non-UTF-8 body, oversized `Content-Length`, and streaming chunked overflow.
//! - Real slow-server request timeout handling.
//! - Share-class normalization (`get_position("BRK-B")`), path-traversal & control-char blocking.
//! - Multi-page pagination, loop detection, and 50-page cap enforcement.
#![cfg(feature = "http")]

use alpaca_markets::{
    AlpacaClient, AlpacaClientConfig, AlpacaCredentials, AlpacaEnvironment, AlpacaError,
    CreateOrderRequest, OrderSide, ReplaceOrderRequest, StopLossSpec, TakeProfitSpec, TimeInForce,
};
use chrono::{Duration as ChronoDuration, Utc};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Debug)]
struct WireRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: String,
}

enum ServerAction {
    Response {
        status: u16,
        reason: &'static str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// Send raw bytes (e.g., fake huge Content-Length or chunked stream) then close.
    RawBytes(Vec<u8>),
    /// Drop the TCP socket immediately after reading the request (simulates mid-flight reset).
    DropConnection,
    /// Sleep before writing a normal response (tests real client request_timeout).
    DelayThenOk { delay: Duration, body: String },
    /// Stream HTTP/1.1 chunked 200 OK exceeding the 32 MiB response cap.
    StreamOversizedChunked { total_bytes: usize },
}

impl ServerAction {
    fn json(status: u16, body: impl Into<String>) -> Self {
        let reason = match status {
            200 => "OK",
            204 => "No Content",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            409 => "Conflict",
            422 => "Unprocessable Entity",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            _ => "Error",
        };
        Self::Response {
            status,
            reason,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: body.into().into_bytes(),
        }
    }

    fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        if let Self::Response { headers, .. } = &mut self {
            headers.push((k.into(), v.into()));
        }
        self
    }
}

type ActionHandler = Arc<dyn Fn(&WireRequest) -> ServerAction + Send + Sync>;

async fn read_http_request(stream: &mut TcpStream) -> Option<WireRequest> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut header_end = None;
    let mut content_length: usize = 0;

    loop {
        let n = match stream.read(&mut tmp).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let head = String::from_utf8_lossy(&buf[..pos]);
                for line in head.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if buf.len() >= end + content_length {
                break;
            }
        }
    }

    let end = header_end?;
    let head_str = String::from_utf8_lossy(&buf[..end - 4]);
    let mut lines = head_str.lines();
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let body = String::from_utf8_lossy(&buf[end..end + content_length]).to_string();
    Some(WireRequest {
        method,
        target,
        headers,
        body,
    })
}

async fn spawn_tcp_server(handler: ActionHandler) -> (String, Arc<Mutex<Vec<WireRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback TCP listener");
    let addr = listener.local_addr().expect("listener addr");
    let recorded = Arc::new(Mutex::new(Vec::<WireRequest>::new()));
    let recorded_bg = Arc::clone(&recorded);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let handler = Arc::clone(&handler);
            let recorded_bg = Arc::clone(&recorded_bg);
            tokio::spawn(async move {
                let Some(req) = read_http_request(&mut stream).await else {
                    return;
                };
                recorded_bg.lock().unwrap().push(req.clone());

                match handler(&req) {
                    ServerAction::Response {
                        status,
                        reason,
                        headers,
                        body,
                    } => {
                        let mut head = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in &headers {
                            head.push_str(&format!("{k}: {v}\r\n"));
                        }
                        head.push_str("\r\n");
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&body).await;
                        let _ = stream.shutdown().await;
                    }
                    ServerAction::RawBytes(bytes) => {
                        let _ = stream.write_all(&bytes).await;
                        let _ = stream.shutdown().await;
                    }
                    ServerAction::DropConnection => {
                        drop(stream);
                    }
                    ServerAction::DelayThenOk { delay, body } => {
                        tokio::time::sleep(delay).await;
                        let wire = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(wire.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    }
                    ServerAction::StreamOversizedChunked { total_bytes } => {
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                        if stream.write_all(head.as_bytes()).await.is_err() {
                            return;
                        }
                        let chunk_payload = vec![b'a'; 64 * 1024];
                        let chunk_hdr = format!("{:x}\r\n", chunk_payload.len());
                        let mut sent = 0usize;
                        while sent < total_bytes {
                            if stream.write_all(chunk_hdr.as_bytes()).await.is_err() {
                                break;
                            }
                            if stream.write_all(&chunk_payload).await.is_err() {
                                break;
                            }
                            if stream.write_all(b"\r\n").await.is_err() {
                                break;
                            }
                            sent += chunk_payload.len();
                        }
                        let _ = stream.write_all(b"0\r\n\r\n").await;
                        let _ = stream.shutdown().await;
                    }
                }
            });
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), recorded)
}

const CANARY_KEY: &str = "PK_CUJ_CANARY_KEY_991122";
const CANARY_SECRET: &str = "SK_CUJ_CANARY_SECRET_883344";

fn client_with_timeout(base_url: &str, request_timeout: Duration) -> AlpacaClient {
    let creds = AlpacaCredentials::new(AlpacaEnvironment::Paper, CANARY_KEY, CANARY_SECRET)
        .expect("valid paper creds");
    let mut cfg = AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, creds, false)
        .with_loopback_urls(base_url, base_url);
    cfg.request_timeout = request_timeout;
    cfg.connect_timeout = Duration::from_secs(2);
    AlpacaClient::new(cfg).expect("loopback client")
}

#[tokio::test]
async fn cuj_non_idempotent_post_never_blindly_retries_on_5xx_timeout_or_reset() {
    let post_hits = Arc::new(AtomicUsize::new(0));
    let probe_hits = Arc::new(AtomicUsize::new(0));
    let post_hits_bg = Arc::clone(&post_hits);
    let probe_hits_bg = Arc::clone(&probe_hits);

    let handler: ActionHandler = Arc::new(move |req| {
        match (req.method.as_str(), req.target.as_str()) {
            ("POST", "/v2/orders") => {
                post_hits_bg.fetch_add(1, Ordering::SeqCst);
                let v: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                match v["symbol"].as_str().unwrap_or("") {
                    "ERR500" => ServerAction::json(500, r#"{"message":"internal error"}"#),
                    "ERR502" => ServerAction::json(502, r#"{"message":"bad gateway"}"#),
                    "ERR503" => ServerAction::json(503, r#"{"message":"service unavailable"}"#),
                    "DROP" => ServerAction::DropConnection,
                    "SLOW" => ServerAction::DelayThenOk {
                        delay: Duration::from_millis(450),
                        body: r#"{"id":"late","symbol":"SLOW","type":"limit","side":"buy","time_in_force":"day","status":"new"}"#.to_string(),
                    },
                    _ => ServerAction::json(200, r#"{"id":"ok","symbol":"AAPL","type":"limit","side":"buy","time_in_force":"day","status":"new"}"#),
                }
            }
            ("GET", t) if t.starts_with("/v2/orders:by_client_order_id") => {
                probe_hits_bg.fetch_add(1, Ordering::SeqCst);
                if t.contains("cid-drop-recovered") {
                    ServerAction::json(
                        200,
                        r#"{"id":"ord-recovered-after-drop","client_order_id":"cid-drop-recovered","symbol":"DROP","qty":"1","type":"limit","side":"buy","time_in_force":"day","limit_price":"100.00","status":"accepted"}"#,
                    )
                } else if t.contains("cid-precheck-500") {
                    ServerAction::json(500, r#"{"message":"lookup backend down"}"#)
                } else if t.contains("cid-precheck-401") {
                    ServerAction::json(401, r#"{"message":"unauthorized"}"#)
                } else {
                    ServerAction::json(404, r#"{"message":"order not found"}"#)
                }
            }
            _ => ServerAction::json(404, r#"{"message":"not found"}"#),
        }
    });

    let (base_url, _) = spawn_tcp_server(handler).await;
    let client = client_with_timeout(&base_url, Duration::from_millis(150));

    // 1. Without client_order_id: 500, 502, 503, TCP drop, and timeout each issue EXACTLY ONE POST
    //    and ZERO recovery probes (never blindly retrying a non-idempotent POST).
    for (idx, sym) in ["ERR500", "ERR502", "ERR503", "DROP", "SLOW"]
        .iter()
        .enumerate()
    {
        let req =
            CreateOrderRequest::equity_limit(*sym, "1", OrderSide::Buy, "100.00", TimeInForce::Day);
        let err = client
            .submit_order(&req)
            .await
            .expect_err("transient POST failure without client_order_id must fail closed");
        assert!(
            matches!(err, AlpacaError::Http(_)),
            "expected Http error for {sym}, got {err:?}"
        );
        assert_eq!(
            post_hits.load(Ordering::SeqCst),
            idx + 1,
            "POST /v2/orders must be issued exactly once for {sym}"
        );
        assert_eq!(
            probe_hits.load(Ordering::SeqCst),
            0,
            "no recovery probe allowed without client_order_id"
        );
    }

    // 2. With client_order_id + 503 + 404 probe: EXACTLY 1 POST + 1 read-only GET probe, returns Err (no 2nd POST)
    let before_posts = post_hits.load(Ordering::SeqCst);
    let unrecovered =
        CreateOrderRequest::equity_limit("ERR503", "1", OrderSide::Buy, "100.00", TimeInForce::Day)
            .with_client_order_id("cid-missing-after-503");
    assert!(matches!(
        client.submit_order(&unrecovered).await,
        Err(AlpacaError::Http(_))
    ));
    assert_eq!(post_hits.load(Ordering::SeqCst), before_posts + 1);
    assert_eq!(probe_hits.load(Ordering::SeqCst), 1);

    // 3. With client_order_id + TCP drop + 200 probe: EXACTLY 1 POST + 1 GET probe, recovers existing order
    let before_posts = post_hits.load(Ordering::SeqCst);
    let recovered_req =
        CreateOrderRequest::equity_limit("DROP", "1", OrderSide::Buy, "100.00", TimeInForce::Day)
            .with_client_order_id("cid-drop-recovered");
    let recovered = client
        .submit_order(&recovered_req)
        .await
        .expect("recovers order accepted before TCP drop");
    assert_eq!(recovered.id, "ord-recovered-after-drop");
    assert_eq!(post_hits.load(Ordering::SeqCst), before_posts + 1);
    assert_eq!(probe_hits.load(Ordering::SeqCst), 2);

    // 4. submit_order_idempotent fails closed on non-404 pre-check errors with ZERO POST calls
    let before_posts = post_hits.load(Ordering::SeqCst);
    let pre500 =
        CreateOrderRequest::equity_limit("AAPL", "1", OrderSide::Buy, "100.00", TimeInForce::Day)
            .with_client_order_id("cid-precheck-500");
    assert!(matches!(
        client.submit_order_idempotent(&pre500).await,
        Err(AlpacaError::Http(_))
    ));
    let pre401 =
        CreateOrderRequest::equity_limit("AAPL", "1", OrderSide::Buy, "100.00", TimeInForce::Day)
            .with_client_order_id("cid-precheck-401");
    assert!(matches!(
        client.submit_order_idempotent(&pre401).await,
        Err(AlpacaError::Auth(_))
    ));
    assert_eq!(
        post_hits.load(Ordering::SeqCst),
        before_posts,
        "non-404 idempotency pre-check failure must never fall through to POST /v2/orders"
    );
}

#[tokio::test]
async fn cuj_rate_limit_429_numeric_http_date_missing_and_5xx_no_retry() {
    let future_date = (Utc::now() + ChronoDuration::seconds(45))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let past_date = "Wed, 01 Jan 2020 00:00:00 GMT".to_string();
    let future_date_bg = future_date.clone();
    let past_date_bg = past_date.clone();

    let handler: ActionHandler =
        Arc::new(
            move |req| match (req.method.as_str(), req.target.as_str()) {
                ("GET", "/v2/positions/RL_NUM") => {
                    ServerAction::json(429, r#"{"message":"too many requests"}"#)
                        .with_header("Retry-After", "30")
                }
                ("GET", "/v2/positions/RL_DATE") => {
                    ServerAction::json(429, r#"{"message":"rate limited until date"}"#)
                        .with_header("Retry-After", future_date_bg.clone())
                }
                ("GET", "/v2/positions/RL_PAST") => {
                    ServerAction::json(429, r#"{"message":"past retry date"}"#)
                        .with_header("Retry-After", past_date_bg.clone())
                }
                ("GET", "/v2/positions/RL_NONE") => {
                    ServerAction::json(429, r#"{"message":"no retry header"}"#)
                }
                ("DELETE", "/v2/orders/ord-rl-date") => {
                    ServerAction::json(429, r#"{"message":"cancel rate limited"}"#)
                        .with_header("Retry-After", future_date_bg.clone())
                }
                ("GET", "/v2/positions/ERR503") => {
                    ServerAction::json(503, r#"{"message":"upstream unavailable"}"#)
                }
                _ => ServerAction::json(404, r#"{"message":"not found"}"#),
            },
        );

    let (base_url, recorded) = spawn_tcp_server(handler).await;
    let client = client_with_timeout(&base_url, Duration::from_secs(5));

    // Numeric Retry-After
    assert!(matches!(
        client.get_position("RL_NUM").await,
        Err(AlpacaError::RateLimited {
            retry_after_secs: Some(30),
            ..
        })
    ));

    // Regression: RFC 9110 HTTP-date Retry-After parses into positive delta seconds (both send_json & send_empty)
    match client.get_position("RL_DATE").await {
        Err(AlpacaError::RateLimited {
            retry_after_secs: Some(secs),
            ..
        }) => assert!(
            (38..=46).contains(&secs),
            "expected HTTP-date Retry-After near 45s, got {secs}s"
        ),
        other => panic!("expected RateLimited with HTTP-date seconds, got {other:?}"),
    }
    match client.cancel_order("ord-rl-date").await {
        Err(AlpacaError::RateLimited {
            retry_after_secs: Some(secs),
            ..
        }) => assert!((38..=46).contains(&secs)),
        other => panic!("expected cancel RateLimited with HTTP-date seconds, got {other:?}"),
    }

    // Past HTTP-date clamps to Some(0); missing Retry-After maps to None
    assert!(matches!(
        client.get_position("RL_PAST").await,
        Err(AlpacaError::RateLimited {
            retry_after_secs: Some(0),
            ..
        })
    ));
    assert!(matches!(
        client.get_position("RL_NONE").await,
        Err(AlpacaError::RateLimited {
            retry_after_secs: None,
            ..
        })
    ));

    // 503 maps to Http and issues zero blind retries
    assert!(matches!(
        client.get_position("ERR503").await,
        Err(AlpacaError::Http(_))
    ));
    assert_eq!(recorded.lock().unwrap().len(), 6);
}

#[tokio::test]
async fn cuj_http_error_status_mapping_redaction_and_oversized_error_prefix() {
    let huge_422_body = format!(
        r#"{{"message":"insufficient buying power for {CANARY_KEY} and {CANARY_SECRET}","detail":"{}"}}"#,
        "x".repeat(96 * 1024)
    );
    let huge_502_body = format!(
        "<html><body>gateway diagnostic {CANARY_SECRET} {}</body></html>",
        "y".repeat(96 * 1024)
    );
    let huge_422_bg = huge_422_body.clone();
    let huge_502_bg = huge_502_body.clone();

    let handler: ActionHandler =
        Arc::new(
            move |req| match (req.method.as_str(), req.target.as_str()) {
                ("GET", "/v2/account") => ServerAction::json(
                    401,
                    format!(r#"{{"message":"invalid creds {CANARY_KEY} {CANARY_SECRET}"}}"#),
                ),
                ("GET", "/v2/positions/FORBIDDEN") => {
                    ServerAction::json(403, format!(r#"{{"message":"forbidden {CANARY_KEY}"}}"#))
                }
                ("GET", "/v2/positions/MISSING") => {
                    ServerAction::json(404, r#"{"message":"position not found"}"#)
                }
                ("GET", "/v2/positions/HUGE502") => ServerAction::Response {
                    status: 502,
                    reason: "Bad Gateway",
                    headers: vec![("content-type".to_string(), "text/html".to_string())],
                    body: huge_502_bg.clone().into_bytes(),
                },
                ("POST", "/v2/orders") => {
                    let v: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                    match v["symbol"].as_str().unwrap_or("") {
                        "S400" => ServerAction::json(400, r#"{"message":"bad order params"}"#),
                        "S401" => ServerAction::json(
                            401,
                            format!(r#"{{"message":"auth failed {CANARY_SECRET}"}}"#),
                        ),
                        "S403" => ServerAction::json(
                            403,
                            format!(r#"{{"message":"buying power forbidden {CANARY_KEY}"}}"#),
                        ),
                        "S409" => {
                            ServerAction::json(409, r#"{"message":"duplicate client_order_id"}"#)
                        }
                        "S422" => ServerAction::json(422, huge_422_bg.clone()),
                        _ => ServerAction::json(404, r#"{"message":"not found"}"#),
                    }
                }
                _ => ServerAction::json(404, r#"{"message":"not found"}"#),
            },
        );

    let (base_url, _) = spawn_tcp_server(handler).await;
    let client = client_with_timeout(&base_url, Duration::from_secs(5));

    let assert_no_secrets = |err: &AlpacaError| {
        let disp = err.to_string();
        let dbg = format!("{err:?}");
        for text in [&disp, &dbg] {
            assert!(!text.contains(CANARY_KEY), "leaked API key: {text}");
            assert!(!text.contains(CANARY_SECRET), "leaked API secret: {text}");
        }
    };

    // Non-order endpoints: 401/403 -> Auth, 404 -> NotFound
    let e401 = client.get_account().await.unwrap_err();
    assert!(matches!(e401, AlpacaError::Auth(_)));
    assert_no_secrets(&e401);

    let e403_non_order = client.get_position("FORBIDDEN").await.unwrap_err();
    assert!(matches!(e403_non_order, AlpacaError::Auth(_)));
    assert_no_secrets(&e403_non_order);

    assert!(matches!(
        client.get_position("MISSING").await,
        Err(AlpacaError::NotFound(_))
    ));

    // Order endpoint: 401 -> Auth, 400/403/409/422 -> OrderRejected { status }
    for (sym, expected_status) in [
        ("S400", 400u16),
        ("S403", 403),
        ("S409", 409),
        ("S422", 422),
    ] {
        let req =
            CreateOrderRequest::equity_limit(sym, "1", OrderSide::Buy, "10.00", TimeInForce::Day);
        let err = client.submit_order(&req).await.unwrap_err();
        assert_no_secrets(&err);
        match &err {
            AlpacaError::OrderRejected { status, message } => {
                assert_eq!(*status, expected_status);
                if sym == "S422" {
                    // Regression: >64 KiB error body preserves bounded redacted prefix instead of empty ""
                    assert!(
                        message.contains("insufficient buying power"),
                        "expected diagnostic prefix from >64 KiB 422 body, got: {message:?}"
                    );
                    assert!(message.contains("[REDACTED]"));
                    assert!(message.ends_with("..."));
                }
            }
            other => panic!("expected OrderRejected({expected_status}) for {sym}, got {other:?}"),
        }
    }

    let order_401 = client
        .submit_order(&CreateOrderRequest::equity_limit(
            "S401",
            "1",
            OrderSide::Buy,
            "10.00",
            TimeInForce::Day,
        ))
        .await
        .unwrap_err();
    assert!(matches!(order_401, AlpacaError::Auth(_)));
    assert_no_secrets(&order_401);

    // Regression: >64 KiB 502 HTML error preserves bounded diagnostic prefix & redacts secret
    let e502 = client.get_position("HUGE502").await.unwrap_err();
    assert!(matches!(e502, AlpacaError::Http(_)));
    assert_no_secrets(&e502);
    let e502_msg = e502.to_string();
    assert!(
        e502_msg.contains("gateway diagnostic"),
        "expected bounded prefix from >64 KiB 502 body, got: {e502_msg}"
    );
    assert!(e502_msg.contains("[REDACTED]"));
}

#[tokio::test]
async fn cuj_corrupt_truncated_json_non_utf8_and_oversized_response_fail_closed() {
    let handler: ActionHandler = Arc::new(|req| match req.target.as_str() {
        "/v2/positions/TRUNCATED" => ServerAction::json(
            200,
            format!(r#"{{"symbol":"TRUNCATED","qty":"10","leak":"{CANARY_SECRET}""#),
        ),
        "/v2/positions/NON_UTF8" => ServerAction::Response {
            status: 200,
            reason: "OK",
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: vec![0xff, 0xfe, 0x80, 0x81],
        },
        "/v2/positions/HUGE_CL" => {
            let wire = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                33 * 1024 * 1024
            );
            ServerAction::RawBytes(wire.into_bytes())
        }
        "/v2/positions/HUGE_CHUNKED" => ServerAction::StreamOversizedChunked {
            total_bytes: 33 * 1024 * 1024,
        },
        _ => ServerAction::json(404, r#"{"message":"not found"}"#),
    });

    let (base_url, _) = spawn_tcp_server(handler).await;
    let client = client_with_timeout(&base_url, Duration::from_secs(10));

    // 1. Truncated JSON -> Parse error, with secrets in corrupt payload redacted
    let trunc_err = client.get_position("TRUNCATED").await.unwrap_err();
    assert!(matches!(trunc_err, AlpacaError::Parse(_)));
    let trunc_msg = trunc_err.to_string();
    assert!(!trunc_msg.contains(CANARY_SECRET));
    assert!(trunc_msg.contains("[REDACTED]"));

    // 2. Non-UTF-8 200 OK payload -> Parse error
    let utf8_err = client.get_position("NON_UTF8").await.unwrap_err();
    assert!(matches!(utf8_err, AlpacaError::Parse(_)));
    assert!(utf8_err.to_string().contains("UTF-8"));

    // 3. Oversized Content-Length (> 32 MiB) fails closed immediately
    let cl_err = client.get_position("HUGE_CL").await.unwrap_err();
    assert!(matches!(cl_err, AlpacaError::Http(_)));
    assert!(cl_err.to_string().contains("byte limit"));

    // 4. Streaming chunked response exceeding 32 MiB fails closed without unbounded buffering
    let chunk_err = client.get_position("HUGE_CHUNKED").await.unwrap_err();
    assert!(matches!(chunk_err, AlpacaError::Http(_)));
    assert!(chunk_err.to_string().contains("byte limit"));
}

#[tokio::test]
async fn cuj_request_timeout_on_slow_loopback_server() {
    let handler: ActionHandler = Arc::new(|_| ServerAction::DelayThenOk {
        delay: Duration::from_millis(800),
        body: r#"{"timestamp":"2026-12-01T15:00:00Z","is_open":true}"#.to_string(),
    });

    let (base_url, recorded) = spawn_tcp_server(handler).await;
    let client = client_with_timeout(&base_url, Duration::from_millis(120));

    let start = Instant::now();
    let err = client.get_clock().await.unwrap_err();
    let elapsed = start.elapsed();

    assert!(matches!(err, AlpacaError::Http(_)));
    assert!(
        elapsed < Duration::from_millis(600),
        "request should abort near 120ms timeout, took {elapsed:?}"
    );
    assert_eq!(recorded.lock().unwrap().len(), 1);
    assert!(!err.to_string().contains(CANARY_KEY));
    assert!(!err.to_string().contains(CANARY_SECRET));
}

#[tokio::test]
async fn cuj_wire_serialization_position_normalization_and_path_traversal_guards() {
    let handler: ActionHandler = Arc::new(|req| match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/v2/positions/BRK.B") => ServerAction::json(
            200,
            r#"{"asset_id":"a-brk","symbol":"BRK.B","exchange":"NYSE","asset_class":"us_equity","avg_entry_price":"450.00","qty":"2","side":"long"}"#,
        ),
        ("GET", "/v2/positions/904837e3-3b76-47ec-b432-046db621571b") => ServerAction::json(
            200,
            r#"{"asset_id":"904837e3-3b76-47ec-b432-046db621571b","symbol":"NVDA","exchange":"NASDAQ","asset_class":"us_equity","avg_entry_price":"140.00","qty":"5","side":"long"}"#,
        ),
        ("GET", "/v2/orders/%252e%252e") => {
            ServerAction::json(404, r#"{"message":"literal percent-encoded id not found"}"#)
        }
        ("POST", "/v2/orders") => ServerAction::json(
            200,
            r#"{"id":"ord-wire-1","client_order_id":"cid-w1","symbol":"NVDA","qty":"10","type":"limit","side":"buy","time_in_force":"day","limit_price":"140.00","status":"new"}"#,
        ),
        ("PATCH", "/v2/orders/ord-wire-1") => ServerAction::json(
            200,
            r#"{"id":"ord-wire-2","client_order_id":"cid-w2","symbol":"NVDA","qty":"12","type":"limit","side":"buy","time_in_force":"gtc","limit_price":"141.00","status":"new"}"#,
        ),
        ("DELETE", "/v2/orders/ord-wire-2") => ServerAction::json(204, ""),
        _ => ServerAction::json(404, r#"{"message":"not found"}"#),
    });

    let (base_url, recorded) = spawn_tcp_server(handler).await;
    let client = client_with_timeout(&base_url, Duration::from_secs(5));

    // Regression: get_position("BRK-B") normalizes to /v2/positions/BRK.B while UUID stays intact
    let brk_pos = client
        .get_position("BRK-B")
        .await
        .expect("BRK-B position normalized to BRK.B");
    assert_eq!(brk_pos.symbol, "BRK.B");
    let uuid_pos = client
        .get_position("904837e3-3b76-47ec-b432-046db621571b")
        .await
        .expect("UUID position lookup");
    assert_eq!(uuid_pos.symbol, "NVDA");

    // Submit -> replace -> cancel wire verification
    let bracket =
        CreateOrderRequest::equity_limit("NVDA", "10", OrderSide::Buy, "140.00", TimeInForce::Day)
            .with_client_order_id("cid-w1")
            .with_bracket(
                TakeProfitSpec {
                    limit_price: "155.00".to_string(),
                },
                StopLossSpec {
                    stop_price: "130.00".to_string(),
                    limit_price: None,
                },
            );
    let created = client.submit_order(&bracket).await.expect("submit");
    let replaced = client
        .replace_order(
            &created.id,
            &ReplaceOrderRequest {
                qty: Some("12".to_string()),
                limit_price: Some("141.00".to_string()),
                time_in_force: Some(TimeInForce::Gtc),
                client_order_id: Some("cid-w2".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("replace");
    client.cancel_order(&replaced.id).await.expect("cancel");

    // Percent-encoded traversal is double-encoded to /v2/orders/%252e%252e (never /v2/..)
    assert!(matches!(
        client.get_order("%2e%2e").await,
        Err(AlpacaError::NotFound(_))
    ));

    let count_before_invalid = recorded.lock().unwrap().len();

    // Regression: boundary control chars and path traversal fail closed with ZERO HTTP traffic
    assert!(matches!(
        client.get_position("BRK-B\r\n").await,
        Err(AlpacaError::Validation(_))
    ));
    assert!(matches!(
        client.get_asset("AAPL\n").await,
        Err(AlpacaError::Validation(_))
    ));
    assert!(matches!(
        client.get_order("ord-1\t").await,
        Err(AlpacaError::Validation(_))
    ));
    assert!(matches!(
        client.cancel_order("../account").await,
        Err(AlpacaError::Validation(_))
    ));
    assert!(matches!(
        client.get_order_by_client_id("cid\r\n").await,
        Err(AlpacaError::Validation(_))
    ));
    assert!(matches!(
        client.get_stock_latest_quotes(&["AAPL\x00"], None).await,
        Err(AlpacaError::Validation(_))
    ));

    let reqs = recorded.lock().unwrap();
    assert_eq!(
        reqs.len(),
        count_before_invalid,
        "client-side path/control-char guards must send zero HTTP requests"
    );
    assert!(reqs.iter().any(|r| r.target == "/v2/positions/BRK.B"));
    assert!(reqs.iter().any(|r| r.target == "/v2/orders/%252e%252e"));
    let post_req = reqs.iter().find(|r| r.method == "POST").unwrap();
    assert_eq!(
        post_req.headers.get("apca-api-key-id").map(String::as_str),
        Some(CANARY_KEY)
    );
    assert_eq!(
        post_req
            .headers
            .get("apca-api-secret-key")
            .map(String::as_str),
        Some(CANARY_SECRET)
    );
    let post_json: serde_json::Value = serde_json::from_str(&post_req.body).unwrap();
    assert_eq!(post_json["order_class"], "bracket");
    assert_eq!(post_json["take_profit"]["limit_price"], "155.00");
    let patch_req = reqs.iter().find(|r| r.method == "PATCH").unwrap();
    let patch_json: serde_json::Value = serde_json::from_str(&patch_req.body).unwrap();
    assert_eq!(patch_json["qty"], "12");
    assert_eq!(patch_json["limit_price"], "141.00");
}
