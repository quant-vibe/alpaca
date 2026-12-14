//! Async Alpaca Trading API v2 & Market Data v2 REST client.

use crate::config::{AlpacaClientConfig, AlpacaCredentials, AlpacaEnvironment};
use crate::error::{parse_retry_after_secs, redact_secrets, sanitize_error_body, AlpacaError};
use crate::models::{
    Account, Asset, AssetClass, Clock, CreateOrderRequest, EventContract, FillActivity,
    ListFillActivitiesParams, ListOrdersParams, OptionContractsResponse, Order, OrderSide,
    Position, QueryOrderStatus, ReplaceOrderRequest, TimeInForce,
};
use crate::prediction::{
    canonicalize_prediction_order_request, format_prediction_price_cents,
    validate_prediction_price_usd, PredictionContract,
};
use crate::validation::{canonicalize_replace_order_request, canonicalize_standard_order_request};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Duration;

pub use crate::symbols::{
    canonicalize_equity_symbol_from_alpaca, encode_path_segment, encode_query_component,
    format_occ_option_symbol, format_occ_option_symbol_compact, is_occ_option_symbol,
    normalize_equity_symbol_for_alpaca, parse_occ_option_symbol, to_alpaca_wire_symbol,
    validate_client_order_id, ParsedOccOption, MAX_CLIENT_ORDER_ID_LEN,
};

const MAX_ALPACA_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_ALPACA_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Build the hardened `reqwest::Client` shared across Alpaca integrations (no redirects,
/// sensitive auth headers, rustls TLS, explicit connect and request timeouts).
pub fn build_alpaca_http_client(
    credentials: &AlpacaCredentials,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<Client, AlpacaError> {
    if connect_timeout.is_zero() || request_timeout.is_zero() {
        return Err(AlpacaError::Validation(
            "connect_timeout and request_timeout must be non-zero".to_string(),
        ));
    }
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    let mut key_hdr = HeaderValue::from_str(credentials.api_key()).map_err(|_| {
        AlpacaError::Auth("Alpaca API key contains invalid HTTP header bytes".to_string())
    })?;
    let mut sec_hdr = HeaderValue::from_str(credentials.api_secret()).map_err(|_| {
        AlpacaError::Auth("Alpaca API secret contains invalid HTTP header bytes".to_string())
    })?;
    key_hdr.set_sensitive(true);
    sec_hdr.set_sensitive(true);
    headers.insert("APCA-API-KEY-ID", key_hdr);
    headers.insert("APCA-API-SECRET-KEY", sec_hdr);

    let secrets = [credentials.api_key(), credentials.api_secret()];
    Client::builder()
        .default_headers(headers)
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| {
            AlpacaError::Http(format!(
                "failed to build HTTP client: {}",
                redact_secrets(&e.without_url().to_string(), &secrets)
            ))
        })
}

/// Normalize hyphenated US share-class tickers (`BRK-B` -> `BRK.B`) while leaving UUID asset IDs
/// and non-share-class identifiers intact.
fn normalize_asset_lookup_identifier(raw: &str) -> String {
    let trimmed = raw.trim_matches(' ');
    if let Some((stem, suffix)) = trimmed.split_once('-') {
        if (1..=5).contains(&stem.len())
            && stem.bytes().all(|b| b.is_ascii_alphabetic())
            && suffix.len() == 1
            && suffix.as_bytes()[0].is_ascii_alphabetic()
        {
            return format!(
                "{}.{}",
                stem.to_ascii_uppercase(),
                suffix.to_ascii_uppercase()
            );
        }
    }
    trimmed.to_string()
}

/// Async Alpaca Trading API v2 & Market Data v2 client (`MIT OR Apache-2.0`).
#[derive(Clone)]
pub struct AlpacaClient {
    pub(crate) config: AlpacaClientConfig,
    http: Client,
    trading_base: String,
    pub(crate) data_base: String,
}

impl fmt::Debug for AlpacaClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlpacaClient")
            .field("config", &self.config)
            .field("http", &"<reqwest::Client>")
            .field("trading_base", &redact_secrets(&self.trading_base, &[]))
            .field("data_base", &redact_secrets(&self.data_base, &[]))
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

        let http = build_alpaca_http_client(
            &config.credentials,
            config.connect_timeout,
            config.request_timeout,
        )?;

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

    async fn read_body_bounded(
        mut resp: reqwest::Response,
        max_bytes: usize,
        method: &Method,
        path: &str,
        secrets: &[&str],
    ) -> Result<String, AlpacaError> {
        if let Some(cl) = resp.content_length() {
            if cl > max_bytes as u64 {
                return Err(AlpacaError::Http(format!(
                    "Alpaca {method} {path} response exceeded {max_bytes} byte limit (content-length={cl})"
                )));
            }
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            AlpacaError::Http(format!(
                "Alpaca {method} {path} body read error: {}",
                redact_secrets(&e.without_url().to_string(), secrets)
            ))
        })? {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(AlpacaError::Http(format!(
                    "Alpaca {method} {path} response exceeded {max_bytes} byte limit"
                )));
            }
            buf.extend_from_slice(&chunk);
        }
        String::from_utf8(buf).map_err(|e| {
            AlpacaError::Parse(format!(
                "Alpaca {method} {path} response body is not valid UTF-8: {e}"
            ))
        })
    }

    async fn read_error_body_prefix(mut resp: reqwest::Response, max_bytes: usize) -> String {
        let mut buf = Vec::new();
        while buf.len() < max_bytes {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    let remaining = max_bytes - buf.len();
                    let take = chunk.len().min(remaining);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < chunk.len() {
                        break;
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    pub(crate) async fn send_json<T, B>(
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
                redact_secrets(&e.without_url().to_string(), &secrets)
            ))
        })?;

        let status = resp.status();
        let retry_after_secs = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| parse_retry_after_secs(s, chrono::Utc::now()));

        if !status.is_success() {
            let text = Self::read_error_body_prefix(resp, MAX_ALPACA_ERROR_BODY_BYTES).await;
            return Err(self.map_http_error(
                status,
                &method,
                path,
                &text,
                retry_after_secs,
                order_endpoint,
            ));
        }

        let text =
            Self::read_body_bounded(resp, MAX_ALPACA_RESPONSE_BYTES, &method, path, &secrets)
                .await?;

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
                    redact_secrets(&e.without_url().to_string(), &secrets)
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
            .and_then(|s| parse_retry_after_secs(s, chrono::Utc::now()));
        let text = Self::read_error_body_prefix(resp, MAX_ALPACA_ERROR_BODY_BYTES).await;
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
        if status.is_redirection() {
            return AlpacaError::InvalidEndpoint(format!(
                "unexpected redirect HTTP {} on {method} {path} (blocked for SSRF safety)",
                status.as_u16()
            ));
        }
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

    /// Fetch current Alpaca market clock (`GET /v2/clock`).
    pub async fn get_clock(&self) -> Result<Clock, AlpacaError> {
        self.send_json::<Clock, ()>(
            &self.trading_base,
            Method::GET,
            "/v2/clock",
            &[],
            None,
            false,
        )
        .await
    }

    /// Fetch asset metadata by symbol or UUID (`GET /v2/assets/{symbol}`).
    ///
    /// Normalizes US share-class tickers (`BRK-B` -> `BRK.B`) while leaving UUIDs untouched.
    pub async fn get_asset(&self, symbol_or_id: &str) -> Result<Asset, AlpacaError> {
        let normalized = normalize_asset_lookup_identifier(symbol_or_id);
        let encoded = encode_path_segment(&normalized, "symbol")?;
        let path = format!("/v2/assets/{encoded}");
        self.send_json::<Asset, ()>(&self.trading_base, Method::GET, &path, &[], None, false)
            .await
    }

    /// Query a single page of tradable option contracts (`GET /v2/options/contracts`).
    pub async fn get_option_contracts_page(
        &self,
        underlying_symbols: &[&str],
        expiration_date: Option<&str>,
        contract_type: Option<&str>,
        limit: Option<u16>,
        page_token: Option<&str>,
    ) -> Result<OptionContractsResponse, AlpacaError> {
        let mut query = Vec::new();
        if !underlying_symbols.is_empty() {
            let joined = underlying_symbols
                .iter()
                .map(|s| normalize_equity_symbol_for_alpaca(s))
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
        let eff_limit = limit.unwrap_or(1000).clamp(1, 1000);
        query.push(("limit".to_string(), eff_limit.to_string()));
        if let Some(tok) = page_token.map(str::trim).filter(|t| !t.is_empty()) {
            query.push(("page_token".to_string(), tok.to_string()));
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

    /// Query tradable option contracts (`GET /v2/options/contracts`), automatically following
    /// `next_page_token` so chains exceeding 1000 contracts are never silently truncated.
    pub async fn get_option_contracts(
        &self,
        underlying_symbols: &[&str],
        expiration_date: Option<&str>,
        contract_type: Option<&str>,
        limit: Option<u16>,
    ) -> Result<OptionContractsResponse, AlpacaError> {
        const MAX_PAGES: usize = 50;
        let mut all_contracts = Vec::new();
        let mut page_token: Option<String> = None;
        let mut seen_tokens: HashSet<String> = HashSet::new();
        for _ in 0..MAX_PAGES {
            let page = self
                .get_option_contracts_page(
                    underlying_symbols,
                    expiration_date,
                    contract_type,
                    limit,
                    page_token.as_deref(),
                )
                .await?;
            all_contracts.extend(page.option_contracts);
            match page
                .next_page_token
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
            {
                Some(next_tok) => {
                    if !seen_tokens.insert(next_tok.clone()) {
                        return Err(AlpacaError::Parse(
                            "option contracts pagination returned repeated next_page_token"
                                .to_string(),
                        ));
                    }
                    page_token = Some(next_tok);
                }
                None => {
                    return Ok(OptionContractsResponse {
                        option_contracts: all_contracts,
                        next_page_token: None,
                    });
                }
            }
        }
        Err(AlpacaError::Parse(format!(
            "option contracts pagination exceeded {MAX_PAGES} pages with unread next_page_token"
        )))
    }

    /// Fetch Kalshi-backed prediction contract metadata (`GET /v2/assets/{alpaca_symbol}`).
    pub async fn get_prediction_contract(
        &self,
        contract: &PredictionContract,
    ) -> Result<EventContract, AlpacaError> {
        let alpaca_sym = contract.to_alpaca_symbol();
        let encoded = encode_path_segment(&alpaca_sym, "prediction symbol")?;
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

    /// Fetch a single open position by symbol or asset UUID (`GET /v2/positions/{symbol}`).
    ///
    /// Normalizes US share-class tickers (`BRK-B` -> `BRK.B`) while leaving UUIDs untouched.
    pub async fn get_position(&self, symbol: &str) -> Result<Position, AlpacaError> {
        let normalized = normalize_asset_lookup_identifier(symbol);
        let encoded = encode_path_segment(&normalized, "symbol")?;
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
                .map(|s| to_alpaca_wire_symbol(s, None))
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

    /// List fill execution activities (`GET /v2/account/activities/FILL`).
    pub async fn list_fill_activities(
        &self,
        params: &ListFillActivitiesParams,
    ) -> Result<Vec<FillActivity>, AlpacaError> {
        let mut query = Vec::new();
        if let Some(dir) = params
            .direction
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            query.push(("direction".to_string(), dir.to_string()));
        }
        let page_size = params.page_size.unwrap_or(100).clamp(1, 100);
        query.push(("page_size".to_string(), page_size.to_string()));
        if let Some(tok) = params
            .page_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            query.push(("page_token".to_string(), tok.to_string()));
        }
        if let Some(after) = params.after {
            query.push(("after".to_string(), after.to_rfc3339()));
        }
        if let Some(until) = params.until {
            query.push(("until".to_string(), until.to_rfc3339()));
        }
        self.send_json::<Vec<FillActivity>, ()>(
            &self.trading_base,
            Method::GET,
            "/v2/account/activities/FILL",
            &query,
            None,
            false,
        )
        .await
    }

    /// Fetch an order by broker order ID (`GET /v2/orders/{order_id}`).
    pub async fn get_order(&self, order_id: &str) -> Result<Order, AlpacaError> {
        let encoded = encode_path_segment(order_id, "order_id")?;
        let path = format!("/v2/orders/{encoded}");
        self.send_json::<Order, ()>(&self.trading_base, Method::GET, &path, &[], None, false)
            .await
    }

    /// Fetch an order by idempotent `client_order_id` (`GET /v2/orders:by_client_order_id`).
    pub async fn get_order_by_client_id(
        &self,
        client_order_id: &str,
    ) -> Result<Order, AlpacaError> {
        let validated = validate_client_order_id(client_order_id)?;
        let query = vec![("client_order_id".to_string(), validated)];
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
    /// Enforces fail-closed client-side order validation across all asset classes:
    /// - Validates `qty` XOR `notional` (positive finite), `client_order_id` bounds, order-type
    ///   price requirements, `extended_hours=true` equity LIMIT+DAY rules, and bracket/OTO/OCO
    ///   directional leg geometry.
    /// - For prediction contracts (flagged via `req.prediction_market` or `.Y`/`.N` event symbol):
    ///   enforces `LIMIT` order type, exact `$0.01-$0.99` price bounds, integer `qty >= 1`, valid
    ///   `YES`/`NO` outcome, and (on `Buy`) queries positions + open orders to reject simultaneous
    ///   opposite-side (`YES` + `NO`) exposure in the same market.
    /// - On ambiguous transport/5xx errors when `client_order_id` is set, probes
    ///   `GET /v2/orders:by_client_order_id` once to recover an order accepted by Alpaca before
    ///   the response dropped (never issuing a blind duplicate `POST`).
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
        if let Some(ref cid) = req.client_order_id {
            validate_client_order_id(cid)?;
        }

        let is_prediction =
            req.prediction_market || PredictionContract::detect(&req.symbol, None).is_some();
        let outgoing = if is_prediction {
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
            normalized
        } else {
            canonicalize_standard_order_request(req)?
        };

        let wire_req = &outgoing;
        match self
            .send_json::<Order, CreateOrderRequest>(
                &self.trading_base,
                Method::POST,
                "/v2/orders",
                &[],
                Some(wire_req),
                true,
            )
            .await
        {
            Ok(order) => Ok(order),
            Err(err @ AlpacaError::Http(_)) => {
                if let Some(cid) = wire_req
                    .client_order_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if let Ok(existing) = self.get_order_by_client_id(cid).await {
                        return Ok(existing);
                    }
                }
                Err(err)
            }
            Err(other) => Err(other),
        }
    }

    /// Idempotently submit an order: if `req.client_order_id` is present and already exists on
    /// Alpaca, returns the existing order without issuing a duplicate `POST /v2/orders`.
    pub async fn submit_order_idempotent(
        &self,
        req: &CreateOrderRequest,
    ) -> Result<Order, AlpacaError> {
        if !self.config.environment.is_paper() && !self.config.allow_live_execution {
            return Err(AlpacaError::LiveExecutionLocked(
                "live Alpaca order submission blocked".to_string(),
            ));
        }
        if let Some(ref raw_cid) = req.client_order_id {
            let cid = validate_client_order_id(raw_cid)?;
            match self.get_order_by_client_id(&cid).await {
                Ok(existing) => return Ok(existing),
                Err(AlpacaError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
        self.submit_order(req).await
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
        let encoded = encode_path_segment(order_id, "order_id")?;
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
        let norm = canonicalize_replace_order_request(req)?;
        let encoded = encode_path_segment(order_id, "order_id")?;
        let path = format!("/v2/orders/{encoded}");
        self.send_json::<Order, ReplaceOrderRequest>(
            &self.trading_base,
            Method::PATCH,
            &path,
            &[],
            Some(&norm),
            true,
        )
        .await
    }

    /// Replace an open prediction contract order with strict `$0.01-$0.99` price-bound,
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
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use crate::config::AlpacaCredentials;

    #[test]
    fn alpaca_client_debug_never_exposes_default_headers_or_api_secrets() {
        let canary_key = "PKCANARY1234567890ABCDEF";
        let canary_sec = "CANARY_ALPACA_SECRET_XYZ987654321";
        let creds = AlpacaCredentials::new(AlpacaEnvironment::Paper, canary_key, canary_sec)
            .expect("valid test credentials");
        let cfg = AlpacaClientConfig::for_environment(AlpacaEnvironment::Paper, creds, false);
        let client = AlpacaClient::new(cfg).expect("client build");
        let dbg = format!("{client:?}");
        assert!(
            !dbg.contains(canary_key),
            "AlpacaClient Debug leaked api_key: {dbg}"
        );
        assert!(
            !dbg.contains(canary_sec),
            "AlpacaClient Debug leaked api_secret: {dbg}"
        );
        assert!(
            !dbg.contains("apca-api-key-id"),
            "AlpacaClient Debug exposed reqwest default_headers: {dbg}"
        );
        assert!(
            !dbg.contains("apca-api-secret-key"),
            "AlpacaClient Debug exposed reqwest default_headers: {dbg}"
        );
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn normalize_asset_lookup_preserves_uuids_and_normalizes_share_classes() {
        assert_eq!(normalize_asset_lookup_identifier("BRK-B"), "BRK.B");
        assert_eq!(normalize_asset_lookup_identifier("bf-b"), "BF.B");
        assert_eq!(
            normalize_asset_lookup_identifier("904837e3-3b76-47ec-b432-046db621571b"),
            "904837e3-3b76-47ec-b432-046db621571b"
        );
    }
}
