//! Async Alpaca Trading API v2 & Market Data v2 REST client.

use crate::config::{AlpacaClientConfig, AlpacaEnvironment};
use crate::error::{redact_secrets, sanitize_error_body, AlpacaError};
use crate::models::{
    Account, Asset, AssetClass, CreateOrderRequest, EventContract, LatestQuotesResponse,
    ListOrdersParams, OptionContractsResponse, Order, OrderSide, Position, PredictionQuote,
    QueryOrderStatus, Quote, ReplaceOrderRequest, Snapshot, SnapshotsResponse, TimeInForce,
};
use crate::prediction::{
    canonicalize_prediction_order_request, format_prediction_price_cents,
    validate_prediction_price_usd, validate_prediction_quote_bounds, PredictionContract,
};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::HashMap;
use std::fmt;

const RFC3986_UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Permissive-licensed async Alpaca Trading API v2 & Market Data v2 client.
#[derive(Clone)]
pub struct AlpacaClient {
    config: AlpacaClientConfig,
    http: Client,
    trading_base: String,
    data_base: String,
}

impl fmt::Debug for AlpacaClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlpacaClient")
            .field("config", &self.config)
            .field("trading_base", &self.trading_base)
            .field("data_base", &self.data_base)
            .finish()
    }
}

impl AlpacaClient {
    /// Construct a validated [`AlpacaClient`] enforcing host allowlists and live-execution locks.
    pub fn new(config: AlpacaClientConfig) -> Result<Self, AlpacaError> {
        config.validate()?;
        let trading_base = config
            .trading_base_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        let data_base = config
            .data_base_url
            .trim()
            .trim_end_matches('/')
            .to_string();

        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let mut key_hdr = HeaderValue::from_str(config.credentials.api_key()).map_err(|_| {
            AlpacaError::Auth("Alpaca API key contains invalid HTTP header bytes".to_string())
        })?;
        key_hdr.set_sensitive(true);
        let mut sec_hdr = HeaderValue::from_str(config.credentials.api_secret()).map_err(|_| {
            AlpacaError::Auth("Alpaca API secret contains invalid HTTP header bytes".to_string())
        })?;
        sec_hdr.set_sensitive(true);
        headers.insert("APCA-API-KEY-ID", key_hdr);
        headers.insert("APCA-API-SECRET-KEY", sec_hdr);

        let http = Client::builder()
            .default_headers(headers)
            .connect_timeout(config.connect_timeout)
            .timeout(config.request_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| AlpacaError::Http(format!("failed to build HTTP client: {e}")))?;

        Ok(Self {
            config,
            http,
            trading_base,
            data_base,
        })
    }

    /// Construct a client from environment variables (`ALPACA_PAPER_*` / `ALPACA_LIVE_*`).
    pub fn from_env(
        environment: AlpacaEnvironment,
        env_override: Option<&HashMap<String, String>>,
    ) -> Result<Self, AlpacaError> {
        let cfg = AlpacaClientConfig::from_env(environment, env_override)?;
        Self::new(cfg)
    }

    #[inline]
    pub fn environment(&self) -> AlpacaEnvironment {
        self.config.environment
    }

    #[inline]
    pub fn trading_base_url(&self) -> &str {
        &self.trading_base
    }

    #[inline]
    pub fn data_base_url(&self) -> &str {
        &self.data_base
    }

    fn secrets(&self) -> [&str; 2] {
        [
            self.config.credentials.api_key(),
            self.config.credentials.api_secret(),
        ]
    }

    fn encode_path_segment(raw: &str, label: &str) -> Result<String, AlpacaError> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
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

    async fn send_json<T, B>(
        &self,
        base_url: &str,
        method: Method,
        path: &str,
        query: &[(String, String)],
        body: Option<&B>,
        order_endpoint: bool,
    ) -> Result<T, AlpacaError>
    where
        T: DeserializeOwned,
        B: Serialize + ?Sized,
    {
        let full_url = format!("{base_url}{path}");
        let mut req = self.http.request(method.clone(), &full_url);
        if !query.is_empty() {
            req = req.query(query);
        }
        if let Some(payload) = body {
            req = req.header(CONTENT_TYPE, "application/json").json(payload);
        }

        let secrets = self.secrets();
        let resp = req.send().await.map_err(|e| {
            AlpacaError::Http(format!(
                "Alpaca {method} {path} transport error: {}",
                redact_secrets(&e.to_string(), &secrets)
            ))
        })?;

        let status = resp.status();
        let retry_after_secs = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());

        let text = resp.text().await.map_err(|e| {
            AlpacaError::Http(format!(
                "Alpaca {method} {path} body read error: {}",
                redact_secrets(&e.to_string(), &secrets)
            ))
        })?;

        if !status.is_success() {
            return Err(self.map_http_error(
                status,
                &method,
                path,
                &text,
                retry_after_secs,
                order_endpoint,
            ));
        }

        serde_json::from_str::<T>(&text).map_err(|e| {
            AlpacaError::Parse(format!(
                "Alpaca {method} {path} JSON decode failed: {e}; body={}",
                sanitize_error_body(&text, &secrets)
            ))
        })
    }

    async fn send_empty(
        &self,
        base_url: &str,
        method: Method,
        path: &str,
        order_endpoint: bool,
    ) -> Result<(), AlpacaError> {
        let full_url = format!("{base_url}{path}");
        let secrets = self.secrets();
        let resp = self
            .http
            .request(method.clone(), &full_url)
            .send()
            .await
            .map_err(|e| {
                AlpacaError::Http(format!(
                    "Alpaca {method} {path} transport error: {}",
                    redact_secrets(&e.to_string(), &secrets)
                ))
            })?;

        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let retry_after_secs = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let text = resp.text().await.unwrap_or_default();
        Err(self.map_http_error(
            status,
            &method,
            path,
            &text,
            retry_after_secs,
            order_endpoint,
        ))
    }

    fn map_http_error(
        &self,
        status: StatusCode,
        method: &Method,
        path: &str,
        body: &str,
        retry_after_secs: Option<u64>,
        order_endpoint: bool,
    ) -> AlpacaError {
        let secrets = self.secrets();
        let snippet = sanitize_error_body(body, &secrets);
        match status.as_u16() {
            401 | 403 if !order_endpoint => AlpacaError::Auth(format!(
                "HTTP {} on {method} {path}: {snippet}",
                status.as_u16()
            )),
            401 => AlpacaError::Auth(format!("HTTP 401 on {method} {path}: {snippet}")),
            404 => AlpacaError::NotFound(format!("HTTP 404 on {method} {path}: {snippet}")),
            429 => AlpacaError::RateLimited {
                retry_after_secs,
                message: format!("HTTP 429 on {method} {path}: {snippet}"),
            },
            code @ (400 | 403 | 409 | 422) if order_endpoint => AlpacaError::OrderRejected {
                status: code,
                message: snippet,
            },
            code => AlpacaError::Http(format!("HTTP {code} on {method} {path}: {snippet}")),
        }
    }

    // -------------------------------------------------------------------------
    // Trading API v2
    // -------------------------------------------------------------------------

    /// Fetch authenticated account balances and trading permissions (`GET /v2/account`).
    pub async fn get_account(&self) -> Result<Account, AlpacaError> {
        self.send_json::<Account, ()>(
            &self.trading_base,
            Method::GET,
            "/v2/account",
            &[],
            None,
            false,
        )
        .await
    }

    /// Fetch asset metadata by symbol or UUID (`GET /v2/assets/{symbol}`).
    pub async fn get_asset(&self, symbol_or_id: &str) -> Result<Asset, AlpacaError> {
        let encoded = Self::encode_path_segment(symbol_or_id, "symbol")?;
        let path = format!("/v2/assets/{encoded}");
        self.send_json::<Asset, ()>(&self.trading_base, Method::GET, &path, &[], None, false)
            .await
    }

    /// Query tradable option contracts (`GET /v2/options/contracts`).
    pub async fn get_option_contracts(
        &self,
        underlying_symbols: &[&str],
        expiration_date: Option<&str>,
        contract_type: Option<&str>,
        limit: Option<u16>,
    ) -> Result<OptionContractsResponse, AlpacaError> {
        let mut query = Vec::new();
        if !underlying_symbols.is_empty() {
            let joined = underlying_symbols
                .iter()
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(",");
            if !joined.is_empty() {
                query.push(("underlying_symbols".to_string(), joined));
            }
        }
        if let Some(exp) = expiration_date {
            query.push(("expiration_date".to_string(), exp.trim().to_string()));
        }
        if let Some(ct) = contract_type {
            query.push(("type".to_string(), ct.trim().to_ascii_lowercase()));
        }
        if let Some(lim) = limit {
            query.push(("limit".to_string(), lim.clamp(1, 1000).to_string()));
        }
        self.send_json::<OptionContractsResponse, ()>(
            &self.trading_base,
            Method::GET,
            "/v2/options/contracts",
            &query,
            None,
            false,
        )
        .await
    }

    /// Fetch Kalshi-backed prediction contract metadata (`GET /v2/assets/{alpaca_symbol}`).
    pub async fn get_prediction_contract(
        &self,
        contract: &PredictionContract,
    ) -> Result<EventContract, AlpacaError> {
        let alpaca_sym = contract.to_alpaca_symbol();
        let encoded = Self::encode_path_segment(&alpaca_sym, "prediction symbol")?;
        let path = format!("/v2/assets/{encoded}");
        let mut ev: EventContract = self
            .send_json::<EventContract, ()>(
                &self.trading_base,
                Method::GET,
                &path,
                &[],
                None,
                false,
            )
            .await?;
        if let Some(ac) = &ev.asset_class {
            let is_non_empty_non_pred = match ac {
                AssetClass::EventContract => false,
                AssetClass::Other(raw) if raw.trim().is_empty() => false,
                _ => true,
            };
            if is_non_empty_non_pred {
                return Err(AlpacaError::Validation(format!(
                    "asset {alpaca_sym} is not a prediction event contract (got asset_class={:?})",
                    ac.as_str()
                )));
            }
        }
        if ev.market_ticker.is_none() {
            ev.market_ticker = Some(contract.market_ticker.clone());
        }
        if ev.outcome.is_none() {
            ev.outcome = Some(contract.outcome.as_str().to_string());
        }
        Ok(ev)
    }

    /// List all open positions (`GET /v2/positions`).
    pub async fn list_positions(&self) -> Result<Vec<Position>, AlpacaError> {
        self.send_json::<Vec<Position>, ()>(
            &self.trading_base,
            Method::GET,
            "/v2/positions",
            &[],
            None,
            false,
        )
        .await
    }

    /// Fetch a single open position by symbol (`GET /v2/positions/{symbol}`).
    pub async fn get_position(&self, symbol: &str) -> Result<Position, AlpacaError> {
        let encoded = Self::encode_path_segment(symbol, "symbol")?;
        let path = format!("/v2/positions/{encoded}");
        self.send_json::<Position, ()>(&self.trading_base, Method::GET, &path, &[], None, false)
            .await
    }

    /// List open, closed, or all orders (`GET /v2/orders`).
    pub async fn list_orders(&self, params: &ListOrdersParams) -> Result<Vec<Order>, AlpacaError> {
        let mut query = vec![
            ("status".to_string(), params.status.as_str().to_string()),
            ("limit".to_string(), params.limit.clamp(1, 500).to_string()),
            ("nested".to_string(), params.nested.to_string()),
        ];
        if let Some(after) = params.after {
            query.push(("after".to_string(), after.to_rfc3339()));
        }
        if let Some(until) = params.until {
            query.push(("until".to_string(), until.to_rfc3339()));
        }
        if let Some(dir) = &params.direction {
            query.push(("direction".to_string(), dir.clone()));
        }
        if !params.symbols.is_empty() {
            let joined = params
                .symbols
                .iter()
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(",");
            if !joined.is_empty() {
                query.push(("symbols".to_string(), joined));
            }
        }

        self.send_json::<Vec<Order>, ()>(
            &self.trading_base,
            Method::GET,
            "/v2/orders",
            &query,
            None,
            false,
        )
        .await
    }

    /// Fetch an order by broker order ID (`GET /v2/orders/{order_id}`).
    pub async fn get_order(&self, order_id: &str) -> Result<Order, AlpacaError> {
        let encoded = Self::encode_path_segment(order_id, "order_id")?;
        let path = format!("/v2/orders/{encoded}");
        self.send_json::<Order, ()>(&self.trading_base, Method::GET, &path, &[], None, false)
            .await
    }

    /// Fetch an order by idempotent `client_order_id` (`GET /v2/orders:by_client_order_id`).
    pub async fn get_order_by_client_id(
        &self,
        client_order_id: &str,
    ) -> Result<Order, AlpacaError> {
        let trimmed = client_order_id.trim();
        if trimmed.is_empty() {
            return Err(AlpacaError::Validation(
                "client_order_id must not be empty".to_string(),
            ));
        }
        let query = vec![("client_order_id".to_string(), trimmed.to_string())];
        self.send_json::<Order, ()>(
            &self.trading_base,
            Method::GET,
            "/v2/orders:by_client_order_id",
            &query,
            None,
            false,
        )
        .await
    }

    /// Submit an order (`POST /v2/orders`) for equities, options, or prediction event contracts.
    ///
    /// For prediction contracts (flagged via `req.prediction_market` or `.Y`/`.N` event symbol):
    /// - Enforces `LIMIT` order type, exact `$0.01–$0.99` price bounds, integer `qty >= 1`, and
    ///   valid `YES`/`NO` outcome.
    /// - On `Buy` orders, queries current positions and open orders to fail-closed and reject
    ///   simultaneous opposite-side (`YES` + `NO`) exposure in the same market.
    pub async fn submit_order(&self, req: &CreateOrderRequest) -> Result<Order, AlpacaError> {
        if !self.config.environment.is_paper() && !self.config.allow_live_execution {
            return Err(AlpacaError::LiveExecutionLocked(
                "live Alpaca order submission blocked".to_string(),
            ));
        }
        if req.symbol.trim().is_empty() {
            return Err(AlpacaError::Validation(
                "order symbol must not be empty".to_string(),
            ));
        }

        let is_prediction =
            req.prediction_market || PredictionContract::detect(&req.symbol, None).is_some();
        let outgoing = if is_prediction {
            // Fast-fail client-side checks (price bounds, outcome, qty, TIF) before any network I/O.
            let (_contract, normalized) = canonicalize_prediction_order_request(req, &[], &[])?;

            if req.side == OrderSide::Buy {
                let positions = self.list_positions().await?;
                let open_orders = self
                    .list_orders(&ListOrdersParams {
                        status: QueryOrderStatus::Open,
                        limit: 500,
                        ..ListOrdersParams::default()
                    })
                    .await?;
                canonicalize_prediction_order_request(req, &positions, &open_orders)?;
            }
            Some(normalized)
        } else {
            None
        };

        let wire_req = outgoing.as_ref().unwrap_or(req);
        self.send_json::<Order, CreateOrderRequest>(
            &self.trading_base,
            Method::POST,
            "/v2/orders",
            &[],
            Some(wire_req),
            true,
        )
        .await
    }

    /// Ergonomic helper to submit a validated Kalshi-backed prediction contract LIMIT order.
    pub async fn submit_prediction_order(
        &self,
        contract: &PredictionContract,
        side: OrderSide,
        qty: u64,
        limit_price_usd: &str,
        time_in_force: TimeInForce,
        client_order_id: Option<String>,
    ) -> Result<Order, AlpacaError> {
        let mut req = CreateOrderRequest::prediction_limit(
            contract.to_alpaca_symbol(),
            qty,
            side,
            limit_price_usd,
            time_in_force,
        );
        if let Some(cid) = client_order_id {
            req = req.with_client_order_id(cid);
        }
        self.submit_order(&req).await
    }

    /// Cancel an open order by ID (`DELETE /v2/orders/{order_id}`).
    pub async fn cancel_order(&self, order_id: &str) -> Result<(), AlpacaError> {
        let encoded = Self::encode_path_segment(order_id, "order_id")?;
        let path = format!("/v2/orders/{encoded}");
        self.send_empty(&self.trading_base, Method::DELETE, &path, true)
            .await
    }

    /// Replace an open order (`PATCH /v2/orders/{order_id}`).
    pub async fn replace_order(
        &self,
        order_id: &str,
        req: &ReplaceOrderRequest,
    ) -> Result<Order, AlpacaError> {
        if !self.config.environment.is_paper() && !self.config.allow_live_execution {
            return Err(AlpacaError::LiveExecutionLocked(
                "live Alpaca order replacement blocked".to_string(),
            ));
        }
        let encoded = Self::encode_path_segment(order_id, "order_id")?;
        let path = format!("/v2/orders/{encoded}");
        self.send_json::<Order, ReplaceOrderRequest>(
            &self.trading_base,
            Method::PATCH,
            &path,
            &[],
            Some(req),
            true,
        )
        .await
    }

    /// Replace an open prediction contract order with strict `$0.01–$0.99` price-bound,
    /// integer qty, and allowed TIF validation.
    pub async fn replace_prediction_order(
        &self,
        order_id: &str,
        req: &ReplaceOrderRequest,
    ) -> Result<Order, AlpacaError> {
        if req.stop_price.is_some() || req.trail.is_some() {
            return Err(AlpacaError::Validation(
                "stop_price and trail are not supported for LIMIT-only prediction contract orders"
                    .to_string(),
            ));
        }
        if let Some(tif) = req.time_in_force {
            if !matches!(tif, TimeInForce::Day | TimeInForce::Gtc | TimeInForce::Ioc) {
                return Err(AlpacaError::Validation(format!(
                    "unsupported time_in_force {tif:?} for prediction contract replace (allowed: DAY, GTC, IOC)"
                )));
            }
        }
        if req.qty.is_none()
            && req.limit_price.is_none()
            && req.time_in_force.is_none()
            && req.client_order_id.is_none()
        {
            return Err(AlpacaError::Validation(
                "prediction order replace requires at least one field to update".to_string(),
            ));
        }

        let mut normalized = req.clone();
        if let Some(limit_price) = &req.limit_price {
            let cents = validate_prediction_price_usd(limit_price)?;
            normalized.limit_price = Some(format_prediction_price_cents(cents)?);
        }
        if let Some(qty_str) = &req.qty {
            let parsed = qty_str.trim().parse::<u64>().map_err(|_| {
                AlpacaError::Validation(format!(
                    "prediction order replace qty must be a positive integer (got {qty_str:?})"
                ))
            })?;
            if parsed == 0 {
                return Err(AlpacaError::Validation(
                    "prediction order replace qty must be >= 1".to_string(),
                ));
            }
            normalized.qty = Some(parsed.to_string());
        }
        self.replace_order(order_id, &normalized).await
    }

    // -------------------------------------------------------------------------
    // Market Data v2 / Options v1beta1 (Equities, Options & Prediction Event Contracts)
    // -------------------------------------------------------------------------

    fn join_symbols(symbols: &[&str]) -> Result<String, AlpacaError> {
        let mut clean = Vec::with_capacity(symbols.len());
        for raw in symbols {
            let sym = raw.trim().to_ascii_uppercase();
            if sym.is_empty() {
                continue;
            }
            if sym.contains(',')
                || sym.contains('/')
                || sym.contains('\\')
                || sym.contains('?')
                || sym.contains('#')
                || sym.chars().any(char::is_whitespace)
            {
                return Err(AlpacaError::Validation(format!(
                    "invalid symbol in market data query: {raw:?}"
                )));
            }
            clean.push(sym);
        }
        if clean.is_empty() {
            return Err(AlpacaError::Validation(
                "at least one symbol is required".to_string(),
            ));
        }
        Ok(clean.join(","))
    }

    fn decode_snapshots_value(
        val: serde_json::Value,
        label: &str,
    ) -> Result<HashMap<String, Snapshot>, AlpacaError> {
        if val.get("snapshots").is_some() {
            let wrapped: SnapshotsResponse = serde_json::from_value(val)
                .map_err(|e| AlpacaError::Parse(format!("{label} snapshots decode error: {e}")))?;
            Ok(wrapped.snapshots)
        } else {
            serde_json::from_value::<HashMap<String, Snapshot>>(val)
                .map_err(|e| AlpacaError::Parse(format!("{label} snapshots map decode error: {e}")))
        }
    }

    /// Fetch latest US equity quotes (`GET /v2/stocks/quotes/latest`).
    pub async fn get_stock_latest_quotes(
        &self,
        symbols: &[&str],
        feed: Option<&str>,
    ) -> Result<HashMap<String, Quote>, AlpacaError> {
        let joined = Self::join_symbols(symbols)?;
        let feed_val = feed
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| self.config.equity_data_feed.clone());
        let query = vec![
            ("symbols".to_string(), joined),
            ("feed".to_string(), feed_val),
        ];
        let resp: LatestQuotesResponse = self
            .send_json::<LatestQuotesResponse, ()>(
                &self.data_base,
                Method::GET,
                "/v2/stocks/quotes/latest",
                &query,
                None,
                false,
            )
            .await?;
        Ok(resp.quotes)
    }

    /// Fetch US equity snapshots (`GET /v2/stocks/snapshots`).
    pub async fn get_stock_snapshots(
        &self,
        symbols: &[&str],
        feed: Option<&str>,
    ) -> Result<HashMap<String, Snapshot>, AlpacaError> {
        let joined = Self::join_symbols(symbols)?;
        let feed_val = feed
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| self.config.equity_data_feed.clone());
        let query = vec![
            ("symbols".to_string(), joined),
            ("feed".to_string(), feed_val),
        ];
        let val: serde_json::Value = self
            .send_json::<serde_json::Value, ()>(
                &self.data_base,
                Method::GET,
                "/v2/stocks/snapshots",
                &query,
                None,
                false,
            )
            .await?;
        Self::decode_snapshots_value(val, "stock")
    }

    /// Fetch latest US option quotes (`GET /v1beta1/options/quotes/latest`).
    pub async fn get_option_latest_quotes(
        &self,
        symbols: &[&str],
        feed: Option<&str>,
    ) -> Result<HashMap<String, Quote>, AlpacaError> {
        let joined = Self::join_symbols(symbols)?;
        let feed_val = feed
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| self.config.options_data_feed.clone());
        let query = vec![
            ("symbols".to_string(), joined),
            ("feed".to_string(), feed_val),
        ];
        let resp: LatestQuotesResponse = self
            .send_json::<LatestQuotesResponse, ()>(
                &self.data_base,
                Method::GET,
                "/v1beta1/options/quotes/latest",
                &query,
                None,
                false,
            )
            .await?;
        Ok(resp.quotes)
    }

    /// Fetch US option snapshots including Greeks (`GET /v1beta1/options/snapshots`).
    pub async fn get_option_snapshots(
        &self,
        symbols: &[&str],
        feed: Option<&str>,
    ) -> Result<HashMap<String, Snapshot>, AlpacaError> {
        let joined = Self::join_symbols(symbols)?;
        let feed_val = feed
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| self.config.options_data_feed.clone());
        let query = vec![
            ("symbols".to_string(), joined),
            ("feed".to_string(), feed_val),
        ];
        let val: serde_json::Value = self
            .send_json::<serde_json::Value, ()>(
                &self.data_base,
                Method::GET,
                "/v1beta1/options/snapshots",
                &query,
                None,
                false,
            )
            .await?;
        Self::decode_snapshots_value(val, "option")
    }

    /// Fetch and validate latest quote for a prediction contract (`GET /v2/events/quotes/latest`).
    ///
    /// Enforces fail-closed binary contract quote bounds (`$0.01 <= bid <= ask <= $0.99`).
    pub async fn get_prediction_latest_quote(
        &self,
        contract: &PredictionContract,
    ) -> Result<PredictionQuote, AlpacaError> {
        let alpaca_sym = contract.to_alpaca_symbol();
        let query = vec![("symbols".to_string(), alpaca_sym.clone())];
        let resp: LatestQuotesResponse = self
            .send_json::<LatestQuotesResponse, ()>(
                &self.data_base,
                Method::GET,
                "/v2/events/quotes/latest",
                &query,
                None,
                false,
            )
            .await?;
        let quote = resp
            .quotes
            .get(&alpaca_sym)
            .or_else(|| {
                resp.quotes
                    .iter()
                    .find(|(k, _)| k.trim().eq_ignore_ascii_case(&alpaca_sym))
                    .map(|(_, v)| v)
            })
            .ok_or_else(|| {
                AlpacaError::NotFound(format!(
                    "missing prediction quote for {alpaca_sym} in response"
                ))
            })?;
        let (bid_cents, ask_cents) =
            validate_prediction_quote_bounds(quote.bid_price, quote.ask_price, &alpaca_sym)?;
        let bid_price = f64::from(bid_cents) / 100.0;
        let ask_price = f64::from(ask_cents) / 100.0;
        Ok(PredictionQuote {
            symbol: alpaca_sym,
            instrument_key: contract.instrument_key(),
            bid_cents,
            ask_cents,
            bid_price,
            ask_price,
            mid_price: (bid_price + ask_price) / 2.0,
            timestamp: quote.timestamp,
        })
    }

    /// Fetch snapshots for prediction event contracts (`GET /v2/events/snapshots`).
    pub async fn get_prediction_snapshots(
        &self,
        contracts: &[PredictionContract],
    ) -> Result<HashMap<String, Snapshot>, AlpacaError> {
        if contracts.is_empty() {
            return Err(AlpacaError::Validation(
                "at least one prediction contract is required".to_string(),
            ));
        }
        let joined = contracts
            .iter()
            .map(PredictionContract::to_alpaca_symbol)
            .collect::<Vec<_>>()
            .join(",");
        let query = vec![("symbols".to_string(), joined)];
        let val: serde_json::Value = self
            .send_json::<serde_json::Value, ()>(
                &self.data_base,
                Method::GET,
                "/v2/events/snapshots",
                &query,
                None,
                false,
            )
            .await?;
        Self::decode_snapshots_value(val, "prediction")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AlpacaCredentials, AlpacaEnvironment};

    #[test]
    fn client_debug_and_http_default_headers_redact_credentials() {
        let raw_key = "PK_CANARY_KEY_987654321";
        let raw_secret = "SK_CANARY_SECRET_ABCDEFGHIJKLMN";
        let creds = AlpacaCredentials::new(AlpacaEnvironment::Paper, raw_key, raw_secret).unwrap();
        let cfg = AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, creds, false);
        let client = AlpacaClient::new(cfg).expect("construct AlpacaClient");

        let client_dbg = format!("{client:?}");
        assert!(
            !client_dbg.contains(raw_key),
            "AlpacaClient Debug leaked raw api_key: {client_dbg}"
        );
        assert!(
            !client_dbg.contains(raw_secret),
            "AlpacaClient Debug leaked raw api_secret: {client_dbg}"
        );
        assert!(client_dbg.contains("[REDACTED]"));

        // Defense-in-depth: underlying reqwest::Client must also mark auth headers sensitive.
        let http_dbg = format!("{:?}", client.http);
        assert!(
            !http_dbg.contains(raw_key),
            "reqwest::Client Debug leaked api_key default header: {http_dbg}"
        );
        assert!(
            !http_dbg.contains(raw_secret),
            "reqwest::Client Debug leaked api_secret default header: {http_dbg}"
        );
    }
}
