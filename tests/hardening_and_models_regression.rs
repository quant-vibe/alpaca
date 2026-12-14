use alpaca_markets::{
    AlpacaClient, AlpacaClientConfig, AlpacaCredentials, AlpacaEnvironment, AlpacaError,
    ListOrdersParams, Order, Position, ReplaceOrderRequest,
};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use zeroize::{Zeroize, ZeroizeOnDrop};

fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}

async fn start_loopback_alpaca_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0_u8; 32768];
                let n = match socket.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");

                let (status, body) = if method == "GET" && path == "/v2/positions" {
                    (
                        "200 OK",
                        r#"[{
                            "asset_id":"asset-aapl",
                            "symbol":"AAPL",
                            "exchange":"NASDAQ",
                            "asset_class":"us_equity",
                            "avg_entry_price":"190.25",
                            "qty":"100",
                            "qty_available":"60",
                            "side":"long",
                            "market_value":"19500.00"
                        }]"#,
                    )
                } else if method == "GET" && path.starts_with("/v2/orders") {
                    (
                        "200 OK",
                        r#"[{
                            "id":"ord-old-1",
                            "client_order_id":"cid-old-1",
                            "symbol":"AAPL",
                            "qty":"40",
                            "type":"limit",
                            "side":"sell",
                            "time_in_force":"day",
                            "limit_price":"200.00",
                            "status":"pending_replace",
                            "replaces":null,
                            "replaced_by":"ord-new-2"
                        }]"#,
                    )
                } else if method == "PATCH" && path == "/v2/orders/ord-old-1" {
                    (
                        "200 OK",
                        r#"{
                            "id":"ord-new-2",
                            "client_order_id":"cid-new-2",
                            "symbol":"AAPL",
                            "qty":"40",
                            "type":"limit",
                            "side":"sell",
                            "time_in_force":"day",
                            "limit_price":"201.00",
                            "status":"new",
                            "replaces":"ord-old-1",
                            "replaced_by":null
                        }"#,
                    )
                } else {
                    ("404 Not Found", r#"{"message":"not found"}"#)
                };

                let raw = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(raw.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    format!("http://127.0.0.1:{}", addr.port())
}

#[test]
fn credentials_reject_pretrim_control_chars_and_implement_zeroize_on_drop() {
    assert_zeroize_on_drop::<AlpacaCredentials>();

    for bad_key in [
        "PK_TEST_123\r\n",
        "\nPK_TEST_123",
        "PK_TEST\t123",
        "PK_TEST_123\x00",
        "PK_TEST_123\x7f",
    ] {
        assert!(
            matches!(
                AlpacaCredentials::new(AlpacaEnvironment::Paper, bad_key, "SK_VALID_SECRET"),
                Err(AlpacaError::Auth(_))
            ),
            "must reject control chars in key {bad_key:?}"
        );
    }

    for bad_secret in [
        "SK_VALID_SECRET\r\n",
        "\tSK_VALID_SECRET",
        "SK_VALID\nSECRET",
        "SK_VALID_SECRET\x1f",
    ] {
        assert!(
            matches!(
                AlpacaCredentials::new(AlpacaEnvironment::Paper, "PK_VALID_KEY", bad_secret),
                Err(AlpacaError::Auth(_))
            ),
            "must reject control chars in secret {bad_secret:?}"
        );
    }

    // from_env also rejects pre-trim control characters rather than silently stripping them.
    let mut env_map = HashMap::new();
    env_map.insert(
        "ALPACA_PAPER_API_KEY".to_string(),
        "PK_ENV_KEY\r\n".to_string(),
    );
    env_map.insert(
        "ALPACA_PAPER_SECRET_KEY".to_string(),
        "SK_ENV_SECRET".to_string(),
    );
    assert!(matches!(
        AlpacaCredentials::from_env(AlpacaEnvironment::Paper, Some(&env_map)),
        Err(AlpacaError::Auth(_))
    ));

    // Plain leading/trailing ASCII spaces remain accepted and trimmed cleanly.
    let mut creds = AlpacaCredentials::new(
        AlpacaEnvironment::Paper,
        "  PK_SPACE_TRIMMED  ",
        "  SK_SPACE_TRIMMED  ",
    )
    .unwrap();
    assert_eq!(creds.api_key(), "PK_SPACE_TRIMMED");
    assert_eq!(creds.api_secret(), "SK_SPACE_TRIMMED");

    // Explicit Zeroize clears both credential fields.
    creds.zeroize();
    assert!(creds.api_key().is_empty());
    assert!(creds.api_secret().is_empty());
}

#[tokio::test]
async fn transport_errors_strip_full_urls_and_query_params_via_without_url() {
    // Bind an ephemeral loopback port and drop the listener immediately so connects fail fast.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = listener.local_addr().unwrap().port();
    drop(listener);

    let closed_base = format!("http://127.0.0.1:{closed_port}");
    let creds = AlpacaCredentials::new(
        AlpacaEnvironment::Paper,
        "PK_CANARY_KEY_WITHOUT_URL",
        "SK_CANARY_SECRET_WITHOUT_URL",
    )
    .unwrap();
    let mut cfg = AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, creds, false)
        .with_loopback_urls(&closed_base, &closed_base);
    cfg.connect_timeout = Duration::from_millis(250);
    cfg.request_timeout = Duration::from_millis(500);
    let client = AlpacaClient::new(cfg).unwrap();

    // send_json path with query parameter: error must strip full request URL & query value.
    let err_json = client
        .get_order_by_client_id("CID_QUERY_CANARY_987654")
        .await
        .unwrap_err();
    let msg_json = err_json.to_string();
    assert!(
        matches!(err_json, AlpacaError::Http(_)),
        "expected Http transport error, got {err_json:?}"
    );
    assert!(
        !msg_json.contains(&closed_base),
        "send_json transport error leaked full base URL: {msg_json}"
    );
    assert!(
        !msg_json.contains("CID_QUERY_CANARY_987654"),
        "send_json transport error leaked query param from URL: {msg_json}"
    );
    assert!(!msg_json.contains("PK_CANARY_KEY_WITHOUT_URL"));
    assert!(!msg_json.contains("SK_CANARY_SECRET_WITHOUT_URL"));

    // send_empty path: error must strip full request URL.
    let err_empty = client.cancel_order("ord-closed-port-1").await.unwrap_err();
    let msg_empty = err_empty.to_string();
    assert!(
        matches!(err_empty, AlpacaError::Http(_)),
        "expected Http transport error, got {err_empty:?}"
    );
    assert!(
        !msg_empty.contains(&closed_base),
        "send_empty transport error leaked full base URL: {msg_empty}"
    );
    assert!(!msg_empty.contains("PK_CANARY_KEY_WITHOUT_URL"));
    assert!(!msg_empty.contains("SK_CANARY_SECRET_WITHOUT_URL"));
}

#[test]
fn position_qty_available_and_order_replace_fields_deserialize_backwards_compatibly() {
    // Omitted qty_available defaults to None
    let legacy_pos: Position = serde_json::from_str(r#"{"symbol":"AAPL","qty":"10"}"#).unwrap();
    assert_eq!(legacy_pos.qty, "10");
    assert_eq!(legacy_pos.qty_available, None);

    // Numeric and string qty_available both deserialize cleanly
    let num_pos: Position =
        serde_json::from_str(r#"{"symbol":"AAPL","qty":10,"qty_available":7.5}"#).unwrap();
    assert_eq!(num_pos.qty_available.as_deref(), Some("7.5"));

    let null_pos: Position =
        serde_json::from_str(r#"{"symbol":"AAPL","qty":"10","qty_available":null}"#).unwrap();
    assert_eq!(null_pos.qty_available, None);

    // Order without replaces/replaced_by remains backwards-compatible
    let legacy_order: Order =
        serde_json::from_str(r#"{"id":"o1","symbol":"AAPL","status":"new"}"#).unwrap();
    assert_eq!(legacy_order.replaces, None);
    assert_eq!(legacy_order.replaced_by, None);

    // Order with replaces/replaced_by and pending_replace status deserializes cleanly
    let replaced_order: Order = serde_json::from_str(
        r#"{
            "id":"o2",
            "symbol":"AAPL",
            "status":"pending_replace",
            "replaces":"o1",
            "replaced_by":"o3"
        }"#,
    )
    .unwrap();
    assert_eq!(replaced_order.status, "pending_replace");
    assert_eq!(replaced_order.replaces.as_deref(), Some("o1"));
    assert_eq!(replaced_order.replaced_by.as_deref(), Some("o3"));
}

#[tokio::test]
async fn loopback_positions_and_replace_orders_populate_new_fields() {
    let base = start_loopback_alpaca_server().await;
    let creds = AlpacaCredentials::new(AlpacaEnvironment::Paper, "PK_LOOP_1", "SK_LOOP_1").unwrap();
    let cfg = AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, creds, false)
        .with_loopback_urls(&base, &base);
    let client = AlpacaClient::new(cfg).unwrap();

    let positions = client.list_positions().await.unwrap();
    assert_eq!(positions.len(), 1);
    assert_eq!(positions[0].qty, "100");
    assert_eq!(positions[0].qty_available.as_deref(), Some("60"));

    let orders = client
        .list_orders(&ListOrdersParams::default())
        .await
        .unwrap();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].status, "pending_replace");
    assert_eq!(orders[0].replaces, None);
    assert_eq!(orders[0].replaced_by.as_deref(), Some("ord-new-2"));

    let replaced = client
        .replace_order(
            "ord-old-1",
            &ReplaceOrderRequest {
                limit_price: Some("201.00".to_string()),
                ..ReplaceOrderRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(replaced.id, "ord-new-2");
    assert_eq!(replaced.replaces.as_deref(), Some("ord-old-1"));
    assert_eq!(replaced.replaced_by, None);
}
