//! Loopback TCP HTTP integration tests covering unified Trading v2, Market Data v2,
//! Options v1beta1, pagination, share-class symbol normalization, client-side validation,
//! idempotent recovery, redirect blocking, and secret redaction.
#![cfg(feature = "http")]

use alpaca_markets::{
    AlpacaClient, AlpacaClientConfig, AlpacaCredentials, AlpacaEnvironment, AlpacaError,
    CreateOrderRequest, ListFillActivitiesParams, OrderClass, OrderSide, OrderType,
    PredictionContract, PredictionOutcome, ReplaceOrderRequest, StockBarsParams, StopLossSpec,
    TakeProfitSpec, TimeInForce,
};
use chrono::DateTime;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Clone)]
struct LoopbackResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: String,
}

impl LoopbackResponse {
    fn json(status: u16, body: impl Into<String>) -> Self {
        let reason = match status {
            200 => "OK",
            204 => "No Content",
            302 => "Found",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            422 => "Unprocessable Entity",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            _ => "Error",
        };
        Self {
            status,
            reason,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: body.into(),
        }
    }

    fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
}

type HandlerFn = Arc<dyn Fn(&RecordedRequest) -> LoopbackResponse + Send + Sync>;

async fn spawn_loopback_server(handler: HandlerFn) -> (String, Arc<Mutex<Vec<RecordedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local addr");
    let recorded = Arc::new(Mutex::new(Vec::<RecordedRequest>::new()));
    let recorded_bg = Arc::clone(&recorded);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let handler = Arc::clone(&handler);
            let recorded_bg = Arc::clone(&recorded_bg);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_length: usize = 0;

                loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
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

                let end = header_end.unwrap();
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
                let req = RecordedRequest {
                    method,
                    target,
                    headers,
                    body,
                };
                recorded_bg.lock().unwrap().push(req.clone());

                let resp = handler(&req);
                let mut wire = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp.status,
                    resp.reason,
                    resp.body.len()
                );
                for (k, v) in &resp.headers {
                    wire.push_str(&format!("{k}: {v}\r\n"));
                }
                wire.push_str("\r\n");
                wire.push_str(&resp.body);
                let _ = stream.write_all(wire.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), recorded)
}

fn paper_client(base_url: &str) -> AlpacaClient {
    let creds = AlpacaCredentials::new(
        AlpacaEnvironment::Paper,
        "PK_LOOPBACK_KEY_12345",
        "SK_LOOPBACK_SECRET_67890",
    )
    .expect("valid paper credentials");
    let cfg = AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, creds, false)
        .with_loopback_urls(base_url, base_url);
    AlpacaClient::new(cfg).expect("loopback client builds")
}

#[tokio::test]
async fn market_data_quotes_bars_and_snapshots_normalize_share_classes_and_paginate() {
    let handler: HandlerFn = Arc::new(|req| match (req.method.as_str(), req.target.as_str()) {
        ("GET", t) if t.starts_with("/v2/stocks/BRK.B/quotes/latest") => LoopbackResponse::json(
            200,
            r#"{
                "quote": {"t": "2026-12-01T15:00:00Z", "bp": 450.10, "bs": 100, "ap": 450.25, "as": 200}
            }"#,
        ),
        ("GET", t) if t.starts_with("/v2/stocks/AAPL/quotes/latest") => LoopbackResponse::json(
            200,
            r#"{"t": "2026-12-01T15:00:00Z", "bp": 230.00, "bs": 50, "ap": 230.05, "as": 75}"#,
        ),
        ("GET", t) if t.starts_with("/v2/stocks/quotes/latest") => LoopbackResponse::json(
            200,
            r#"{
                "quotes": {
                    "BRK.B": {"t": "2026-12-01T15:00:00Z", "bp": 450.10, "bs": 100, "ap": 450.25, "as": 200},
                    "VOD.L": {"t": "2026-12-01T15:00:00Z", "bp": 70.00, "bs": 10, "ap": 70.10, "as": 10}
                }
            }"#,
        ),
        ("GET", t) if t.starts_with("/v2/stocks/bars") && t.contains("page_token=p2") => {
            LoopbackResponse::json(
                200,
                r#"{
                    "bars": {
                        "BRK.B": [
                            {"t": "2026-12-02T00:00:00Z", "o": 451.0, "h": 454.0, "l": 450.5, "c": 453.25, "v": 12000}
                        ]
                    },
                    "next_page_token": null
                }"#,
            )
        }
        ("GET", t) if t.starts_with("/v2/stocks/bars") && t.contains("timeframe=LOOP") => {
            LoopbackResponse::json(
                200,
                r#"{
                    "bars": {},
                    "next_page_token": "stuck-tok"
                }"#,
            )
        }
        ("GET", t) if t.starts_with("/v2/stocks/bars") => LoopbackResponse::json(
            200,
            r#"{
                "bars": {
                    "BRK.B": [
                        {"t": "2026-12-01T00:00:00Z", "o": 448.0, "h": 452.0, "l": 447.5, "c": 451.0, "v": 10000}
                    ]
                },
                "next_page_token": "p2"
            }"#,
        ),
        ("GET", t) if t.starts_with("/v2/stocks/snapshots") && t.contains("page_token=snap2") => {
            LoopbackResponse::json(
                200,
                r#"{
                    "snapshots": {
                        "BF.B": {
                            "latestTrade": {"t": "2026-12-01T15:00:00Z", "p": 42.50, "s": 25}
                        }
                    },
                    "next_page_token": null
                }"#,
            )
        }
        ("GET", t) if t.starts_with("/v2/stocks/snapshots") && t.contains("feed=loop") => {
            LoopbackResponse::json(
                200,
                r#"{
                    "snapshots": {},
                    "next_page_token": "same-snap-tok"
                }"#,
            )
        }
        ("GET", t) if t.starts_with("/v2/stocks/snapshots") => LoopbackResponse::json(
            200,
            r#"{
                "snapshots": {
                    "BRK.B": {
                        "latestTrade": {"t": "2026-12-01T15:00:00Z", "p": 450.20, "s": 40}
                    }
                },
                "next_page_token": "snap2"
            }"#,
        ),
        ("GET", t)
            if t.starts_with("/v1beta1/options/snapshots") && t.contains("page_token=opt2") =>
        {
            LoopbackResponse::json(
                200,
                r#"{
                    "snapshots": {
                        "NVDA261218P00140000": {
                            "impliedVolatility": 0.45,
                            "greeks": {"delta": -0.48, "gamma": 0.03, "theta": -0.04, "vega": 0.13, "rho": -0.03}
                        }
                    }
                }"#,
            )
        }
        ("GET", t) if t.starts_with("/v1beta1/options/snapshots") => LoopbackResponse::json(
            200,
            r#"{
                "snapshots": {
                    "NVDA261218C00140000": {
                        "impliedVolatility": 0.48,
                        "greeks": {"delta": 0.52, "gamma": 0.03, "theta": -0.05, "vega": 0.14, "rho": 0.04}
                    }
                },
                "next_page_token": "opt2"
            }"#,
        ),
        ("GET", t) if t.starts_with("/v2/events/quotes/latest") => LoopbackResponse::json(
            200,
            r#"{
                "quotes": {
                    "kxfed-26dec-t4.25.y": {"t": "2026-12-01T15:00:00Z", "bp": 0.41, "bs": 10, "ap": 0.43, "as": 12}
                }
            }"#,
        ),
        _ => LoopbackResponse::json(404, r#"{"message":"not found"}"#),
    });

    let (base_url, recorded) = spawn_loopback_server(handler).await;
    let client = paper_client(&base_url);

    // Single stock quote: wrapped and bare payloads + share-class normalization
    let brk_q = client
        .get_stock_latest_quote("brk-b", Some("SIP"))
        .await
        .expect("wrapped BRK-B quote");
    assert!((brk_q.bid_price - 450.10).abs() < 1e-9);
    let aapl_q = client
        .get_stock_latest_quote("AAPL", None)
        .await
        .expect("bare AAPL quote");
    assert!((aapl_q.ask_price - 230.05).abs() < 1e-9);

    // Batch stock quotes: egress BRK-B -> BRK.B, ingress BRK.B -> BRK-B, VOD.L preserved
    let quotes = client
        .get_stock_latest_quotes(&["BRK-B", "VOD.L"], None)
        .await
        .expect("batch quotes");
    assert!(quotes.contains_key("BRK-B"));
    assert!(quotes.contains_key("VOD.L"));

    // Invalid symbols rejected client-side
    assert!(matches!(
        client.get_stock_latest_quotes(&[], None).await,
        Err(AlpacaError::Validation(_))
    ));
    assert!(matches!(
        client.get_stock_latest_quotes(&["AAPL?bad=1"], None).await,
        Err(AlpacaError::Validation(_))
    ));

    // Stock bars: multi-page merge + share-class canonicalization + query params
    let mut bar_params = StockBarsParams::new("1Day");
    bar_params.start = Some(
        DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")
            .unwrap()
            .into(),
    );
    bar_params.end = Some(
        DateTime::parse_from_rfc3339("2026-12-03T00:00:00Z")
            .unwrap()
            .into(),
    );
    bar_params.limit = Some(500);
    bar_params.adjustment = Some("split".to_string());
    bar_params.sort = Some("asc".to_string());
    bar_params.feed = Some("sip".to_string());
    let bars = client
        .get_stock_bars(&["BRK-B"], &bar_params)
        .await
        .expect("paginated bars");
    assert_eq!(bars["BRK-B"].len(), 2);
    assert!((bars["BRK-B"][0].close - 451.0).abs() < 1e-9);
    assert!((bars["BRK-B"][1].close - 453.25).abs() < 1e-9);

    // Empty timeframe and repeated bars page_token fail closed
    assert!(matches!(
        client
            .get_stock_bars(&["AAPL"], &StockBarsParams::new("   "))
            .await,
        Err(AlpacaError::Validation(_))
    ));
    assert!(matches!(
        client
            .get_stock_bars(&["AAPL"], &StockBarsParams::new("LOOP"))
            .await,
        Err(AlpacaError::Parse(_))
    ));

    // Paginated stock snapshots canonicalize share-class keys and detect repeated page tokens
    let snaps = client
        .get_stock_snapshots(&["BRK-B", "BF-B"], None)
        .await
        .expect("paginated stock snapshots");
    assert!(snaps.contains_key("BRK-B"));
    assert!(snaps.contains_key("BF-B"));
    assert!(matches!(
        client.get_stock_snapshots(&["AAPL"], Some("loop")).await,
        Err(AlpacaError::Parse(_))
    ));

    // Paginated option snapshots merge both pages
    let opt_snaps = client
        .get_option_snapshots(&["NVDA261218C00140000", "NVDA261218P00140000"], None)
        .await
        .expect("paginated option snapshots");
    assert_eq!(opt_snaps.len(), 2);
    assert_eq!(
        opt_snaps["NVDA261218P00140000"]
            .greeks
            .as_ref()
            .unwrap()
            .delta,
        Some(-0.48)
    );

    // Prediction quote case-insensitive lookup + missing contract NotFound + empty snapshots check
    let fed_yes = PredictionContract::new("KXFED-26DEC-T4.25", PredictionOutcome::Yes).unwrap();
    let pred_q = client
        .get_prediction_latest_quote(&fed_yes)
        .await
        .expect("case-insensitive prediction quote");
    assert_eq!(pred_q.bid_cents, 41);
    assert_eq!(pred_q.ask_cents, 43);

    let missing_pred = PredictionContract::new("KXMISSING-26", PredictionOutcome::No).unwrap();
    assert!(matches!(
        client.get_prediction_latest_quote(&missing_pred).await,
        Err(AlpacaError::NotFound(_))
    ));
    assert!(matches!(
        client.get_prediction_snapshots(&[]).await,
        Err(AlpacaError::Validation(_))
    ));

    // Verify wire paths and auth headers sent to server
    let reqs = recorded.lock().unwrap();
    assert!(!reqs.is_empty());
    assert_eq!(
        reqs[0].headers.get("apca-api-key-id").map(String::as_str),
        Some("PK_LOOPBACK_KEY_12345")
    );
    assert_eq!(
        reqs[0]
            .headers
            .get("apca-api-secret-key")
            .map(String::as_str),
        Some("SK_LOOPBACK_SECRET_67890")
    );
    assert_eq!(
        reqs[0].headers.get("accept").map(String::as_str),
        Some("application/json")
    );
    assert!(reqs
        .iter()
        .any(|r| r.target == "/v2/stocks/BRK.B/quotes/latest?feed=sip"));
    assert!(reqs.iter().any(|r| r
        .target
        .starts_with("/v2/stocks/quotes/latest?symbols=BRK.B%2CVOD.L")));
    assert!(reqs
        .iter()
        .any(|r| r.target.contains("adjustment=split") && r.target.contains("sort=asc")));
}

#[tokio::test]
async fn trading_endpoints_pagination_idempotency_recovery_and_security_guards() {
    let post_count = Arc::new(AtomicUsize::new(0));
    let post_count_bg = Arc::clone(&post_count);

    let handler: HandlerFn = Arc::new(move |req| {
        match (req.method.as_str(), req.target.as_str()) {
            ("GET", "/v2/clock") => LoopbackResponse::json(
                200,
                r#"{"timestamp":"2026-12-01T15:00:00Z","is_open":true,"next_open":"2026-12-02T14:30:00Z","next_close":"2026-12-01T21:00:00Z"}"#,
            ),
            ("GET", "/v2/assets/BRK.B") => LoopbackResponse::json(
                200,
                r#"{"id":"a-brk","class":"us_equity","symbol":"BRK.B","status":"active","tradable":true,"attributes":["overnight_tradable"]}"#,
            ),
            ("GET", "/v2/assets/904837e3-3b76-47ec-b432-046db621571b") => LoopbackResponse::json(
                200,
                r#"{"id":"904837e3-3b76-47ec-b432-046db621571b","class":"us_equity","symbol":"NVDA","status":"active","tradable":true}"#,
            ),
            ("GET", t) if t.starts_with("/v2/options/contracts") && t.contains("page_token=c2") => {
                LoopbackResponse::json(
                    200,
                    r#"{
                    "option_contracts": [
                        {"id":"c2","symbol":"BRKB261218P00450000","status":"active","tradable":true,"expiration_date":"2026-12-18","root_symbol":"BRKB","underlying_symbol":"BRK.B","type":"put","strike_price":"450"}
                    ],
                    "next_page_token": null
                }"#,
                )
            }
            ("GET", t)
                if t.starts_with("/v2/options/contracts")
                    && t.contains("expiration_date=2099-01-01") =>
            {
                LoopbackResponse::json(
                    200,
                    r#"{"option_contracts":[],"next_page_token":"repeat-c"}"#,
                )
            }
            ("GET", t) if t.starts_with("/v2/options/contracts") => LoopbackResponse::json(
                200,
                r#"{
                "option_contracts": [
                    {"id":"c1","symbol":"BRKB261218C00450000","status":"active","tradable":true,"expiration_date":"2026-12-18","root_symbol":"BRKB","underlying_symbol":"BRK.B","type":"call","strike_price":"450"}
                ],
                "next_page_token": "c2"
            }"#,
            ),
            ("GET", t) if t.starts_with("/v2/account/activities/FILL") => LoopbackResponse::json(
                200,
                r#"[
                {"id":"act-1","order_id":"ord-1","symbol":"NVDA","side":"buy","qty":"10","price":"140.25","transaction_time":"2026-12-01T15:01:00Z","cum_qty":"10","leaves_qty":"0","type":"fill"}
            ]"#,
            ),
            ("GET", "/v2/orders:by_client_order_id?client_order_id=cid-existing") => {
                LoopbackResponse::json(
                    200,
                    r#"{"id":"ord-existing","client_order_id":"cid-existing","symbol":"NVDA","qty":"5","type":"limit","side":"buy","time_in_force":"day","limit_price":"140.00","status":"new"}"#,
                )
            }
            ("GET", "/v2/orders:by_client_order_id?client_order_id=cid-recover-500") => {
                LoopbackResponse::json(
                    200,
                    r#"{"id":"ord-recovered","client_order_id":"cid-recover-500","symbol":"NVDA","qty":"3","type":"limit","side":"buy","time_in_force":"day","limit_price":"141.00","status":"accepted"}"#,
                )
            }
            ("GET", "/v2/orders:by_client_order_id?client_order_id=cid-new-idem") => {
                LoopbackResponse::json(404, r#"{"message":"order not found"}"#)
            }
            ("POST", "/v2/orders") => {
                post_count_bg.fetch_add(1, Ordering::SeqCst);
                let v: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let cid = v["client_order_id"].as_str().unwrap_or("");
                if cid == "cid-recover-500" {
                    LoopbackResponse::json(500, r#"{"message":"transient upstream timeout"}"#)
                } else {
                    LoopbackResponse::json(
                        200,
                        format!(
                            r#"{{"id":"ord-fresh","client_order_id":"{cid}","symbol":"NVDA","qty":"2","type":"limit","side":"buy","time_in_force":"day","limit_price":"140.00","status":"new"}}"#
                        ),
                    )
                }
            }
            ("GET", "/v2/positions/REDIRECT_TEST") => {
                LoopbackResponse::json(302, "").with_header("Location", "https://evil.example.com")
            }
            ("GET", "/v2/positions/LEAK_TEST") => LoopbackResponse::json(
                403,
                r#"{"message":"denied PK_LOOPBACK_KEY_12345 SK_LOOPBACK_SECRET_67890 APCA-API-KEY-ID: PKOTHER999 Authorization: Bearer tok_secret_123 https://u:pass@internal.example.com/x?api_key=k999&token=t888"}"#,
            ),
            _ => LoopbackResponse::json(404, r#"{"message":"not found"}"#),
        }
    });

    let (base_url, recorded) = spawn_loopback_server(handler).await;
    let client = paper_client(&base_url);

    // 1. Clock
    let clock = client.get_clock().await.expect("clock");
    assert!(clock.is_open);
    assert_eq!(clock.timestamp, "2026-12-01T15:00:00Z");

    // 2. get_asset normalizes BRK-B -> BRK.B and preserves UUID
    let brk = client.get_asset("BRK-B").await.expect("BRK-B asset");
    assert_eq!(brk.symbol, "BRK.B");
    assert!(brk.is_overnight_tradable());
    let by_uuid = client
        .get_asset("904837e3-3b76-47ec-b432-046db621571b")
        .await
        .expect("UUID asset");
    assert_eq!(by_uuid.symbol, "NVDA");

    // 3. Option contracts pagination + repeated token fail-closed
    let chain = client
        .get_option_contracts(&["BRK-B"], Some("2026-12-18"), None, Some(500))
        .await
        .expect("paginated option contracts");
    assert_eq!(chain.option_contracts.len(), 2);
    assert!(matches!(
        client
            .get_option_contracts(&["BRK-B"], Some("2099-01-01"), None, Some(10))
            .await,
        Err(AlpacaError::Parse(_))
    ));

    // 4. Fill activities
    let fills = client
        .list_fill_activities(&ListFillActivitiesParams {
            direction: Some("asc".to_string()),
            page_size: Some(25),
            ..Default::default()
        })
        .await
        .expect("fill activities");
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].price, "140.25");

    // 5. Idempotent submit returns existing order with ZERO POST calls
    let existing_req =
        CreateOrderRequest::equity_limit("NVDA", "5", OrderSide::Buy, "140.00", TimeInForce::Day)
            .with_client_order_id("cid-existing");
    let existing = client
        .submit_order_idempotent(&existing_req)
        .await
        .expect("idempotent existing");
    assert_eq!(existing.id, "ord-existing");
    assert_eq!(post_count.load(Ordering::SeqCst), 0);

    // 6. Idempotent submit posts once when lookup returns 404
    let new_req =
        CreateOrderRequest::equity_limit("NVDA", "2", OrderSide::Buy, "140.00", TimeInForce::Day)
            .with_client_order_id("cid-new-idem");
    let created = client
        .submit_order_idempotent(&new_req)
        .await
        .expect("idempotent fresh");
    assert_eq!(created.id, "ord-fresh");
    assert_eq!(post_count.load(Ordering::SeqCst), 1);

    // 7. Ambiguous 500 during submit_order recovers via by_client_order_id (no duplicate POST)
    let recover_req =
        CreateOrderRequest::equity_limit("NVDA", "3", OrderSide::Buy, "141.00", TimeInForce::Day)
            .with_client_order_id("cid-recover-500");
    let recovered = client
        .submit_order(&recover_req)
        .await
        .expect("ambiguous 500 recovered");
    assert_eq!(recovered.id, "ord-recovered");
    assert_eq!(post_count.load(Ordering::SeqCst), 2);

    // 8. Client-side validation blocks bad bracket order with ZERO additional HTTP calls
    let before_count = recorded.lock().unwrap().len();
    let bad_bracket =
        CreateOrderRequest::equity_limit("NVDA", "5", OrderSide::Buy, "140.00", TimeInForce::Day)
            .with_bracket(
                TakeProfitSpec {
                    limit_price: "135.00".to_string(),
                },
                StopLossSpec {
                    stop_price: "130.00".to_string(),
                    limit_price: None,
                },
            );
    assert!(matches!(
        client.submit_order(&bad_bracket).await,
        Err(AlpacaError::Validation(_))
    ));
    let mut bad_ext_opt = CreateOrderRequest {
        symbol: "NVDA261218C00140000".to_string(),
        qty: Some("1".to_string()),
        notional: None,
        side: OrderSide::Buy,
        order_type: OrderType::Limit,
        time_in_force: TimeInForce::Day,
        limit_price: Some("5.00".to_string()),
        stop_price: None,
        trail_price: None,
        trail_percent: None,
        extended_hours: Some(true),
        client_order_id: None,
        order_class: Some(OrderClass::Simple),
        take_profit: None,
        stop_loss: None,
        position_intent: None,
        prediction_market: false,
    };
    assert!(matches!(
        client.submit_order(&bad_ext_opt).await,
        Err(AlpacaError::Validation(_))
    ));
    bad_ext_opt.extended_hours = None;
    bad_ext_opt.qty = Some("1.5".to_string());
    assert!(matches!(
        client.submit_order(&bad_ext_opt).await,
        Err(AlpacaError::Validation(_))
    ));
    assert_eq!(
        recorded.lock().unwrap().len(),
        before_count,
        "client-side validation failures must not issue HTTP requests"
    );

    // 9. Redirect blocked fail-closed (SSRF protection)
    assert!(matches!(
        client.get_position("REDIRECT_TEST").await,
        Err(AlpacaError::InvalidEndpoint(_))
    ));

    // 10. Error response redacts explicit creds + headers + Bearer + URI userinfo + query secrets
    let err = client.get_position("LEAK_TEST").await.unwrap_err();
    assert!(matches!(err, AlpacaError::Auth(_)));
    let err_str = err.to_string();
    for secret in [
        "PK_LOOPBACK_KEY_12345",
        "SK_LOOPBACK_SECRET_67890",
        "PKOTHER999",
        "tok_secret_123",
        "u:pass",
        "k999",
        "t888",
    ] {
        assert!(
            !err_str.contains(secret),
            "error leaked sensitive token {secret:?}: {err_str}"
        );
    }
    assert!(err_str.contains("[REDACTED]"));

    // 11. Live-mode client with allow_live_execution=false cannot be constructed
    let live_creds =
        AlpacaCredentials::new(AlpacaEnvironment::Live, "AK_LIVE_KEY_1", "SK_LIVE_SEC_1").unwrap();
    let locked_cfg =
        AlpacaClientConfig::for_environment(AlpacaEnvironment::Live, live_creds, false)
            .with_loopback_urls(&base_url, &base_url);
    assert!(matches!(
        AlpacaClient::new(locked_cfg),
        Err(AlpacaError::LiveExecutionLocked(_))
    ));

    // 12. Replace order validation rejects empty replace before HTTP
    let before_rep = recorded.lock().unwrap().len();
    assert!(matches!(
        client
            .replace_order("ord-1", &ReplaceOrderRequest::default())
            .await,
        Err(AlpacaError::Validation(_))
    ));
    assert_eq!(recorded.lock().unwrap().len(), before_rep);
}

#[tokio::test]
async fn cuj_pagination_multi_page_dst_timestamps_and_max_pages_cap() {
    let bars_pages = Arc::new(AtomicUsize::new(0));
    let snaps_pages = Arc::new(AtomicUsize::new(0));
    let opts_pages = Arc::new(AtomicUsize::new(0));
    let (bars_bg, snaps_bg, opts_bg) = (
        Arc::clone(&bars_pages),
        Arc::clone(&snaps_pages),
        Arc::clone(&opts_pages),
    );

    let handler: HandlerFn = Arc::new(move |req| match req.target.as_str() {
        t if t.starts_with("/v2/stocks/bars") && t.contains("timeframe=DST") => {
            if t.contains("page_token=dst-p2") {
                LoopbackResponse::json(
                    200,
                    r#"{"bars":{"AAPL":[{"t":"2026-03-08T03:30:00-04:00","o":191.0,"h":192.0,"l":190.5,"c":191.5,"v":500}]},"next_page_token":null}"#,
                )
            } else {
                LoopbackResponse::json(
                    200,
                    r#"{"bars":{"AAPL":[{"t":"2026-03-08T01:30:00-05:00","o":190.0,"h":191.0,"l":189.5,"c":190.5,"v":400}]},"next_page_token":"dst-p2"}"#,
                )
            }
        }
        t if t.starts_with("/v2/stocks/bars") && t.contains("timeframe=OVERFLOW") => {
            let n = bars_bg.fetch_add(1, Ordering::SeqCst) + 1;
            LoopbackResponse::json(
                200,
                format!(r#"{{"bars":{{}},"next_page_token":"bars-tok-{n}"}}"#),
            )
        }
        t if t.starts_with("/v2/stocks/snapshots") && t.contains("feed=overflow") => {
            let n = snaps_bg.fetch_add(1, Ordering::SeqCst) + 1;
            LoopbackResponse::json(
                200,
                format!(r#"{{"snapshots":{{}},"next_page_token":"snap-tok-{n}"}}"#),
            )
        }
        t if t.starts_with("/v2/options/contracts") && t.contains("expiration_date=2098-12-31") => {
            let n = opts_bg.fetch_add(1, Ordering::SeqCst) + 1;
            LoopbackResponse::json(
                200,
                format!(r#"{{"option_contracts":[],"next_page_token":"opt-tok-{n}"}}"#),
            )
        }
        _ => LoopbackResponse::json(404, r#"{"message":"not found"}"#),
    });

    let (base_url, _) = spawn_loopback_server(handler).await;
    let client = paper_client(&base_url);

    let dst_bars = client
        .get_stock_bars(&["AAPL"], &StockBarsParams::new("DST"))
        .await
        .expect("DST paginated bars");
    assert_eq!(dst_bars["AAPL"].len(), 2);
    assert_eq!(
        (dst_bars["AAPL"][1].timestamp - dst_bars["AAPL"][0].timestamp).num_seconds(),
        3600
    );

    let bars_err = client
        .get_stock_bars(&["AAPL"], &StockBarsParams::new("OVERFLOW"))
        .await
        .unwrap_err();
    assert!(matches!(bars_err, AlpacaError::Parse(_)) && bars_err.to_string().contains("50 pages"));
    assert_eq!(bars_pages.load(Ordering::SeqCst), 50);

    let snaps_err = client
        .get_stock_snapshots(&["AAPL"], Some("overflow"))
        .await
        .unwrap_err();
    assert!(
        matches!(snaps_err, AlpacaError::Parse(_)) && snaps_err.to_string().contains("50 pages")
    );
    assert_eq!(snaps_pages.load(Ordering::SeqCst), 50);

    let opts_err = client
        .get_option_contracts(&["AAPL"], Some("2098-12-31"), None, Some(10))
        .await
        .unwrap_err();
    assert!(matches!(opts_err, AlpacaError::Parse(_)) && opts_err.to_string().contains("50 pages"));
    assert_eq!(opts_pages.load(Ordering::SeqCst), 50);
}
