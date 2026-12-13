//! Trading, options, market data, and prediction-market integration tests over a real loopback TCP server.
#![cfg(feature = "http")]

use alpaca_markets::{
    AlpacaClient, AlpacaClientConfig, AlpacaCredentials, AlpacaEnvironment, AlpacaError,
    AssetClass, CreateOrderRequest, ListOrdersParams, OrderSide, PositionIntent,
    PredictionContract, PredictionOutcome, QueryOrderStatus, ReplaceOrderRequest, StopLossSpec,
    TakeProfitSpec, TimeInForce,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone, Debug)]
struct CapturedRequest {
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
            400 => "Bad Request",
            401 => "Unauthorized",
            404 => "Not Found",
            422 => "Unprocessable Entity",
            429 => "Too Many Requests",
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

type RouterFn = Arc<dyn Fn(&CapturedRequest) -> LoopbackResponse + Send + Sync>;

async fn spawn_loopback_server(router: RouterFn) -> (String, Arc<Mutex<Vec<CapturedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let captured = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
    let captured_bg = Arc::clone(&captured);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let router = Arc::clone(&router);
            let captured_bg = Arc::clone(&captured_bg);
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
                let req = CapturedRequest {
                    method,
                    target,
                    headers,
                    body,
                };
                captured_bg.lock().unwrap().push(req.clone());

                let resp = router(&req);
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

    (format!("http://127.0.0.1:{}", addr.port()), captured)
}

fn paper_client_for(base_url: &str) -> AlpacaClient {
    let creds = AlpacaCredentials::new(
        AlpacaEnvironment::Paper,
        "PK_TEST_KEY_99",
        "SK_TEST_SECRET_88",
    )
    .expect("valid paper creds");
    let cfg = AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, creds, false)
        .with_loopback_urls(base_url, base_url);
    AlpacaClient::new(cfg).expect("client builds")
}

#[tokio::test]
async fn account_positions_orders_equities_options_and_market_data() {
    let router: RouterFn = Arc::new(|req| match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/v2/account") => LoopbackResponse::json(
            200,
            r#"{
                "id": "acct-paper-1",
                "account_number": "PA123456",
                "status": "ACTIVE",
                "currency": "USD",
                "cash": "25000.00",
                "buying_power": "50000.00",
                "equity": "32000.00",
                "options_trading_level": 2,
                "shorting_enabled": true,
                "trading_blocked": false,
                "account_blocked": false
            }"#,
        ),
        ("GET", "/v2/positions") => LoopbackResponse::json(
            200,
            r#"[
                {
                    "asset_id": "a-eq",
                    "symbol": "NVDA",
                    "exchange": "NASDAQ",
                    "asset_class": "us_equity",
                    "avg_entry_price": "135.00",
                    "qty": "10",
                    "side": "long",
                    "market_value": "1400.00",
                    "current_price": "140.00",
                    "unrealized_pl": "50.00"
                },
                {
                    "asset_id": "a-opt",
                    "symbol": "NVDA261218C00140000",
                    "exchange": "AMEX",
                    "asset_class": "us_option",
                    "avg_entry_price": "4.50",
                    "qty": "2",
                    "side": "long",
                    "market_value": "1000.00",
                    "current_price": "5.00",
                    "unrealized_pl": "100.00"
                },
                {
                    "asset_id": "a-ev",
                    "symbol": "KXFED-26DEC-T4.25.Y",
                    "exchange": "KALSHI",
                    "asset_class": "event_contract",
                    "avg_entry_price": "0.52",
                    "qty": "25",
                    "side": "long",
                    "market_value": "13.75",
                    "current_price": "0.55",
                    "unrealized_pl": "0.75"
                }
            ]"#,
        ),
        ("POST", "/v2/orders") => {
            let v: serde_json::Value = serde_json::from_str(&req.body).unwrap();
            let sym = v["symbol"].as_str().unwrap_or("NVDA");
            let side = v["side"].as_str().unwrap_or("buy");
            let qty = v["qty"].as_str().unwrap_or("1");
            let limit = v["limit_price"].as_str().unwrap_or("140.00");
            let cid = v["client_order_id"].as_str().unwrap_or("cid-default");
            LoopbackResponse::json(
                200,
                format!(
                    r#"{{
                        "id": "ord-created-1",
                        "client_order_id": "{cid}",
                        "symbol": "{sym}",
                        "qty": "{qty}",
                        "filled_qty": "0",
                        "order_class": "simple",
                        "type": "limit",
                        "side": "{side}",
                        "time_in_force": "day",
                        "limit_price": "{limit}",
                        "status": "new"
                    }}"#
                ),
            )
        }
        ("PATCH", "/v2/orders/ord-created-1") => LoopbackResponse::json(
            200,
            r#"{
                "id": "ord-replaced-2",
                "client_order_id": "cid-rep-1",
                "symbol": "NVDA",
                "qty": "15",
                "filled_qty": "0",
                "type": "limit",
                "side": "buy",
                "time_in_force": "gtc",
                "limit_price": "141.25",
                "status": "new"
            }"#,
        ),
        ("DELETE", "/v2/orders/ord-replaced-2") => LoopbackResponse::json(204, ""),
        ("GET", t) if t.starts_with("/v2/stocks/quotes/latest") => LoopbackResponse::json(
            200,
            r#"{
                "quotes": {
                    "NVDA": {"t": "2026-12-01T15:00:00Z", "bp": 139.95, "bs": 200, "ap": 140.05, "as": 300}
                }
            }"#,
        ),
        ("GET", t) if t.starts_with("/v2/stocks/snapshots") => LoopbackResponse::json(
            200,
            r#"{
                "NVDA": {
                    "latestQuote": {"t": "2026-12-01T15:00:00Z", "bp": 139.95, "bs": 200, "ap": 140.05, "as": 300},
                    "latestTrade": {"t": "2026-12-01T15:00:00Z", "p": 140.00, "s": 50}
                }
            }"#,
        ),
        ("GET", t) if t.starts_with("/v1beta1/options/quotes/latest") => LoopbackResponse::json(
            200,
            r#"{
                "quotes": {
                    "NVDA261218C00140000": {"t": "2026-12-01T15:00:00Z", "bp": 4.90, "bs": 10, "ap": 5.10, "as": 12}
                }
            }"#,
        ),
        ("GET", t) if t.starts_with("/v1beta1/options/snapshots") => LoopbackResponse::json(
            200,
            r#"{
                "snapshots": {
                    "NVDA261218C00140000": {
                        "latestQuote": {"t": "2026-12-01T15:00:00Z", "bp": 4.90, "bs": 10, "ap": 5.10, "as": 12},
                        "impliedVolatility": 0.48,
                        "greeks": {"delta": 0.52, "gamma": 0.03, "theta": -0.05, "vega": 0.14, "rho": 0.04}
                    }
                }
            }"#,
        ),
        ("GET", t) if t.starts_with("/v2/events/quotes/latest") => LoopbackResponse::json(
            200,
            r#"{
                "quotes": {
                    "KXFED-26DEC-T4.25.Y": {"t": "2026-12-01T15:00:00Z", "bp": 0.54, "bs": 100, "ap": 0.56, "as": 120}
                }
            }"#,
        ),
        ("GET", t) if t.starts_with("/v2/events/snapshots") => LoopbackResponse::json(
            200,
            r#"{
                "snapshots": {
                    "KXFED-26DEC-T4.25.Y": {
                        "latestQuote": {"t": "2026-12-01T15:00:00Z", "bp": 0.54, "bs": 100, "ap": 0.56, "as": 120},
                        "latestTrade": {"t": "2026-12-01T15:00:00Z", "p": 0.55, "s": 10}
                    }
                }
            }"#,
        ),
        _ => LoopbackResponse::json(404, r#"{"message":"not found"}"#),
    });

    let (base_url, captured) = spawn_loopback_server(router).await;
    let client = paper_client_for(&base_url);

    // 1. Account & auth header verification
    let acct = client.get_account().await.expect("account");
    assert_eq!(acct.id, "acct-paper-1");
    assert_eq!(acct.cash, "25000.00");
    assert_eq!(acct.options_trading_level, Some(2));
    {
        let reqs = captured.lock().unwrap();
        assert_eq!(
            reqs[0].headers.get("apca-api-key-id").unwrap(),
            "PK_TEST_KEY_99"
        );
        assert_eq!(
            reqs[0].headers.get("apca-api-secret-key").unwrap(),
            "SK_TEST_SECRET_88"
        );
    }

    // 2. Positions across equity, option, and prediction event contract
    let positions = client.list_positions().await.expect("positions");
    assert_eq!(positions.len(), 3);
    assert_eq!(positions[0].asset_class, AssetClass::UsEquity);
    assert_eq!(positions[1].asset_class, AssetClass::UsOption);
    assert_eq!(positions[2].asset_class, AssetClass::EventContract);

    // 3. Submit equity bracket order, replace, cancel
    let eq_req =
        CreateOrderRequest::equity_limit("NVDA", "10", OrderSide::Buy, "140.00", TimeInForce::Day)
            .with_client_order_id("cid-eq-1")
            .with_bracket(
                TakeProfitSpec {
                    limit_price: "155.00".to_string(),
                },
                StopLossSpec {
                    stop_price: "130.00".to_string(),
                    limit_price: Some("129.50".to_string()),
                },
            );
    let created = client.submit_order(&eq_req).await.expect("submit equity");
    assert_eq!(created.id, "ord-created-1");
    assert_eq!(created.client_order_id, "cid-eq-1");

    let replaced = client
        .replace_order(
            &created.id,
            &ReplaceOrderRequest {
                qty: Some("15".to_string()),
                limit_price: Some("141.25".to_string()),
                time_in_force: Some(TimeInForce::Gtc),
                client_order_id: Some("cid-rep-1".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("replace order");
    assert_eq!(replaced.id, "ord-replaced-2");
    client
        .cancel_order(&replaced.id)
        .await
        .expect("cancel order");

    // 4. Submit option order
    let opt_req = CreateOrderRequest::option_limit(
        "NVDA261218C00140000",
        2,
        OrderSide::Buy,
        PositionIntent::BuyToOpen,
        "5.10",
    );
    let opt_ord = client.submit_order(&opt_req).await.expect("submit option");
    assert_eq!(opt_ord.symbol, "NVDA261218C00140000");

    // 5. Market Data v2: equities, options, prediction contracts
    let eq_quotes = client
        .get_stock_latest_quotes(&["NVDA"], None)
        .await
        .expect("eq quotes");
    assert!((eq_quotes["NVDA"].bid_price - 139.95).abs() < 1e-6);

    let eq_snaps = client
        .get_stock_snapshots(&["NVDA"], None)
        .await
        .expect("eq snaps");
    assert_eq!(eq_snaps["NVDA"].latest_trade.as_ref().unwrap().price, 140.0);

    let opt_quotes = client
        .get_option_latest_quotes(&["NVDA261218C00140000"], None)
        .await
        .expect("opt quotes");
    assert!((opt_quotes["NVDA261218C00140000"].bid_price - 4.90).abs() < 1e-6);

    let opt_snaps = client
        .get_option_snapshots(&["NVDA261218C00140000"], None)
        .await
        .expect("opt snaps");
    assert_eq!(
        opt_snaps["NVDA261218C00140000"]
            .greeks
            .as_ref()
            .unwrap()
            .delta,
        Some(0.52)
    );
    {
        let reqs = captured.lock().unwrap();
        assert!(reqs
            .iter()
            .any(|r| r.target.starts_with("/v1beta1/options/quotes/latest")));
        assert!(reqs
            .iter()
            .any(|r| r.target.starts_with("/v1beta1/options/snapshots")));
        assert!(!reqs.iter().any(|r| r.target.starts_with("/v2/options/")));
    }

    let contract = PredictionContract::new("KXFED-26DEC-T4.25", PredictionOutcome::Yes).unwrap();
    let pred_q = client
        .get_prediction_latest_quote(&contract)
        .await
        .expect("prediction quote");
    assert_eq!(pred_q.bid_cents, 54);
    assert_eq!(pred_q.ask_cents, 56);
    assert!((pred_q.mid_price - 0.55).abs() < 1e-9);
    assert_eq!(pred_q.instrument_key, "EVENT:KXFED-26DEC-T4.25:YES");

    let pred_snaps = client
        .get_prediction_snapshots(&[contract])
        .await
        .expect("prediction snapshots");
    assert!(pred_snaps.contains_key("KXFED-26DEC-T4.25.Y"));
}

#[tokio::test]
async fn prediction_market_guards_block_bad_prices_and_opposite_side_exposure() {
    let router: RouterFn = Arc::new(|req| match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/v2/positions") => LoopbackResponse::json(
            200,
            r#"[
                {
                    "asset_id": "a-ev-yes",
                    "symbol": "KXFED-26DEC-T4.25.Y",
                    "exchange": "KALSHI",
                    "asset_class": "event_contract",
                    "avg_entry_price": "0.52",
                    "qty": "10",
                    "side": "long"
                }
            ]"#,
        ),
        ("GET", t) if t.starts_with("/v2/orders") => LoopbackResponse::json(
            200,
            r#"[
                {
                    "id": "ord-open-cpi-no",
                    "client_order_id": "cid-cpi-no",
                    "symbol": "KXCPI-26DEC-T3.0.N",
                    "asset_class": "event_contract",
                    "qty": "5",
                    "filled_qty": "0",
                    "type": "limit",
                    "side": "buy",
                    "time_in_force": "day",
                    "limit_price": "0.40",
                    "status": "new"
                }
            ]"#,
        ),
        ("POST", "/v2/orders") => LoopbackResponse::json(
            200,
            r#"{
                "id": "ord-pred-ok",
                "client_order_id": "cid-pred-ok",
                "symbol": "KXFED-26DEC-T4.25.Y",
                "asset_class": "event_contract",
                "qty": "5",
                "filled_qty": "0",
                "type": "limit",
                "side": "buy",
                "time_in_force": "day",
                "limit_price": "0.56",
                "status": "new"
            }"#,
        ),
        ("GET", "/v2/assets/SYNTHEQ.Y") => LoopbackResponse::json(
            200,
            r#"{
                "id": "a-synth-eq",
                "class": "us_equity",
                "symbol": "SYNTHEQ.Y",
                "status": "active",
                "tradable": true
            }"#,
        ),
        ("GET", "/v2/assets/KXFED-26DEC-T4.25.Y") => LoopbackResponse::json(
            200,
            r#"{
                "id": "a-ev-yes",
                "class": "event_contract",
                "symbol": "KXFED-26DEC-T4.25.Y",
                "status": "active",
                "tradable": true
            }"#,
        ),
        ("PATCH", "/v2/orders/ord-pred-ok") => {
            let v: serde_json::Value = serde_json::from_str(&req.body).unwrap();
            let lim = v["limit_price"].as_str().unwrap_or("0.56");
            let qty = v["qty"].as_str().unwrap_or("5");
            LoopbackResponse::json(
                200,
                format!(
                    r#"{{
                        "id": "ord-pred-replaced",
                        "client_order_id": "cid-pred-rep",
                        "symbol": "KXFED-26DEC-T4.25.Y",
                        "asset_class": "event_contract",
                        "qty": "{qty}",
                        "filled_qty": "0",
                        "type": "limit",
                        "side": "buy",
                        "time_in_force": "gtc",
                        "limit_price": "{lim}",
                        "status": "new"
                    }}"#
                ),
            )
        }
        ("GET", t) if t.starts_with("/v2/events/quotes/latest") => LoopbackResponse::json(
            200,
            r#"{
                "quotes": {
                    "KXBAD-26DEC.Y": {"t": "2026-12-01T15:00:00Z", "bp": 0.00, "bs": 10, "ap": 1.00, "as": 10}
                }
            }"#,
        ),
        _ => LoopbackResponse::json(404, r#"{"message":"not found"}"#),
    });

    let (base_url, captured) = spawn_loopback_server(router).await;
    let client = paper_client_for(&base_url);

    let fed_yes = PredictionContract::new("KXFED-26DEC-T4.25", PredictionOutcome::Yes).unwrap();
    let fed_no = PredictionContract::new("KXFED-26DEC-T4.25", PredictionOutcome::No).unwrap();
    let cpi_yes = PredictionContract::new("KXCPI-26DEC-T3.0", PredictionOutcome::Yes).unwrap();

    // 1. Out-of-bounds prices rejected client-side with ZERO HTTP calls
    for bad_px in ["0.00", "1.00", "1.05", "-0.10", "0.555"] {
        let err = client
            .submit_prediction_order(&fed_yes, OrderSide::Buy, 5, bad_px, TimeInForce::Day, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AlpacaError::Validation(_)),
            "expected Validation for {bad_px}"
        );
    }
    assert!(
        captured.lock().unwrap().is_empty(),
        "bad prices must fail before any HTTP call"
    );

    // 2. Opposite-side position (held YES -> buy NO) blocked before POST /v2/orders
    let opp_pos_err = client
        .submit_prediction_order(&fed_no, OrderSide::Buy, 5, "0.45", TimeInForce::Day, None)
        .await
        .unwrap_err();
    assert!(matches!(opp_pos_err, AlpacaError::Validation(_)));
    assert!(opp_pos_err.to_string().contains("simultaneous YES and NO"));
    assert!(
        !captured.lock().unwrap().iter().any(|r| r.method == "POST"),
        "opposite-side position conflict must never issue POST /v2/orders"
    );

    // 3. Opposite-side open BUY order (open NO buy on KXCPI -> buy YES on KXCPI) blocked before POST
    let opp_ord_err = client
        .submit_prediction_order(&cpi_yes, OrderSide::Buy, 5, "0.60", TimeInForce::Day, None)
        .await
        .unwrap_err();
    assert!(matches!(opp_ord_err, AlpacaError::Validation(_)));
    assert!(opp_ord_err.to_string().contains("ord-open-cpi-no"));
    assert!(
        !captured.lock().unwrap().iter().any(|r| r.method == "POST"),
        "opposite-side open order conflict must never issue POST /v2/orders"
    );

    // 4. Same-side BUY (YES on KXFED) succeeds and reaches POST /v2/orders
    let ok = client
        .submit_prediction_order(
            &fed_yes,
            OrderSide::Buy,
            5,
            "0.56",
            TimeInForce::Day,
            Some("cid-pred-ok".to_string()),
        )
        .await
        .expect("same-side buy allowed");
    assert_eq!(ok.id, "ord-pred-ok");
    assert!(captured
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.method == "POST" && r.target == "/v2/orders"));

    // 5. Out-of-bounds prediction quote rejected fail-closed
    let bad_contract = PredictionContract::new("KXBAD-26DEC", PredictionOutcome::Yes).unwrap();
    let q_err = client
        .get_prediction_latest_quote(&bad_contract)
        .await
        .unwrap_err();
    assert!(matches!(q_err, AlpacaError::Validation(_)));

    // 6. replace_prediction_order enforces price bounds, no stop/trail, allowed TIF, non-empty, and canonicalizes
    for bad_rep in [
        ReplaceOrderRequest {
            limit_price: Some("1.00".to_string()),
            ..Default::default()
        },
        ReplaceOrderRequest {
            stop_price: Some("0.40".to_string()),
            ..Default::default()
        },
        ReplaceOrderRequest {
            trail: Some("0.05".to_string()),
            ..Default::default()
        },
        ReplaceOrderRequest {
            time_in_force: Some(TimeInForce::Fok),
            ..Default::default()
        },
        ReplaceOrderRequest::default(),
    ] {
        let rep_err = client
            .replace_prediction_order("ord-pred-ok", &bad_rep)
            .await
            .unwrap_err();
        assert!(matches!(rep_err, AlpacaError::Validation(_)));
    }
    let replaced = client
        .replace_prediction_order(
            "ord-pred-ok",
            &ReplaceOrderRequest {
                qty: Some(" 8 ".to_string()),
                limit_price: Some("0.6".to_string()),
                time_in_force: Some(TimeInForce::Gtc),
                ..Default::default()
            },
        )
        .await
        .expect("valid prediction replace succeeds");
    assert_eq!(replaced.limit_price.as_deref(), Some("0.60"));
    assert_eq!(replaced.qty.as_deref(), Some("8"));

    // 7. Dash-suffix -NO symbol without prediction_market=true still triggers guards & cannot bypass
    let mut dash_no_req = CreateOrderRequest::equity_limit(
        "kxfed-26dec-t4.25-no",
        "3",
        OrderSide::Buy,
        "0.45",
        TimeInForce::Day,
    );
    dash_no_req.prediction_market = false;
    let dash_err = client.submit_order(&dash_no_req).await.unwrap_err();
    assert!(matches!(dash_err, AlpacaError::Validation(_)));
    assert!(dash_err.to_string().contains("simultaneous YES and NO"));

    // 8. Dash-suffix same-side BUY canonicalizes symbol to .Y and limit_price "0.5" -> "0.50" on wire
    let mut dash_yes_req = CreateOrderRequest::equity_limit(
        " kxfed-26dec-t4.25-yes ",
        "4",
        OrderSide::Buy,
        "0.5",
        TimeInForce::Day,
    );
    dash_yes_req.prediction_market = false;
    client
        .submit_order(&dash_yes_req)
        .await
        .expect("canonicalized same-side buy");
    {
        let reqs = captured.lock().unwrap();
        let last_post = reqs.iter().rev().find(|r| r.method == "POST").unwrap();
        let body: serde_json::Value = serde_json::from_str(&last_post.body).unwrap();
        assert_eq!(body["symbol"], "KXFED-26DEC-T4.25.Y");
        assert_eq!(body["limit_price"], "0.50");
        assert_eq!(body["qty"], "4");
    }

    // 9. get_prediction_contract rejects non-prediction asset classes fail-closed
    let synth_eq = PredictionContract::new("SYNTHEQ", PredictionOutcome::Yes).unwrap();
    let cls_err = client.get_prediction_contract(&synth_eq).await.unwrap_err();
    assert!(matches!(cls_err, AlpacaError::Validation(_)));
    let valid_ev = client
        .get_prediction_contract(&fed_yes)
        .await
        .expect("valid event contract");
    assert_eq!(valid_ev.asset_class, Some(AssetClass::EventContract));
}

#[tokio::test]
async fn error_mapping_redacts_secrets_and_parses_rate_limit() {
    let router: RouterFn = Arc::new(|req| match req.target.as_str() {
        "/v2/account" => LoopbackResponse::json(
            401,
            r#"{"message":"forbidden for PK_TEST_KEY_99 and SK_TEST_SECRET_88"}"#,
        ),
        t if t.starts_with("/v2/orders") => {
            LoopbackResponse::json(429, r#"{"message":"rate limit"}"#)
                .with_header("Retry-After", "12")
        }
        _ => LoopbackResponse::json(404, r#"{"message":"missing"}"#),
    });

    let (base_url, _) = spawn_loopback_server(router).await;
    let client = paper_client_for(&base_url);

    let auth_err = client.get_account().await.unwrap_err();
    assert!(matches!(auth_err, AlpacaError::Auth(_)));
    let msg = auth_err.to_string();
    assert!(!msg.contains("PK_TEST_KEY_99"));
    assert!(!msg.contains("SK_TEST_SECRET_88"));
    assert!(msg.contains("[REDACTED]"));

    let rl_err = client
        .list_orders(&ListOrdersParams {
            status: QueryOrderStatus::All,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(
        rl_err,
        AlpacaError::RateLimited {
            retry_after_secs: Some(12),
            ..
        }
    ));

    // Path traversal blocked client-side
    let trav_err = client.get_order("../account").await.unwrap_err();
    assert!(matches!(trav_err, AlpacaError::Validation(_)));
}
