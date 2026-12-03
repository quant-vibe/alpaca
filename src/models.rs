//! Typed Serde models for Alpaca Trading API v2 & Market Data v2 (equities, options,
//! and Kalshi-backed prediction market event contracts).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Alpaca asset class tag (resilient to newly added broker asset classes).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AssetClass {
    UsEquity,
    UsOption,
    Crypto,
    EventContract,
    Other(String),
}

impl AssetClass {
    /// Parse a wire asset class string into a normalized [`AssetClass`].
    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "us_equity" => Self::UsEquity,
            "us_option" => Self::UsOption,
            "crypto" | "crypto_perp" => Self::Crypto,
            "event_contract" | "event_contracts" | "prediction" | "prediction_market" | "event" => {
                Self::EventContract
            }
            other => Self::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::UsEquity => "us_equity",
            Self::UsOption => "us_option",
            Self::Crypto => "crypto",
            Self::EventContract => "event_contract",
            Self::Other(s) => s.as_str(),
        }
    }

    #[inline]
    pub fn is_prediction(&self) -> bool {
        matches!(self, Self::EventContract)
    }
}

impl Serialize for AssetClass {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AssetClass {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::parse_str(&raw))
    }
}

/// Alpaca Trading API v2 `/v2/account` response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    #[serde(default)]
    pub account_number: String,
    #[serde(default)]
    pub status: String,
    #[serde(default = "default_usd")]
    pub currency: String,
    #[serde(default)]
    pub cash: String,
    #[serde(default)]
    pub buying_power: String,
    #[serde(default)]
    pub non_marginable_buying_power: Option<String>,
    #[serde(default)]
    pub equity: String,
    #[serde(default)]
    pub portfolio_value: Option<String>,
    #[serde(default)]
    pub options_trading_level: Option<u8>,
    #[serde(default)]
    pub shorting_enabled: bool,
    #[serde(default)]
    pub trading_blocked: bool,
    #[serde(default)]
    pub account_blocked: bool,
    #[serde(default)]
    pub pattern_day_trader: bool,
}

fn default_usd() -> String {
    "USD".to_string()
}

/// Alpaca Trading API v2 `/v2/assets/{symbol}` response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Asset {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "class", default = "default_other_asset_class")]
    pub asset_class: AssetClass,
    #[serde(default)]
    pub exchange: String,
    pub symbol: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub tradable: bool,
    #[serde(default)]
    pub marginable: bool,
    #[serde(default)]
    pub shortable: bool,
    #[serde(default)]
    pub fractionable: bool,
    #[serde(default)]
    pub attributes: Vec<String>,
    #[serde(default)]
    pub overnight_tradable: Option<bool>,
}

fn default_other_asset_class() -> AssetClass {
    AssetClass::Other(String::new())
}

/// Alpaca Trading API v2 `/v2/options/contracts` item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OptionContract {
    #[serde(default)]
    pub id: String,
    pub symbol: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub tradable: bool,
    #[serde(default)]
    pub expiration_date: String,
    #[serde(default)]
    pub root_symbol: String,
    #[serde(default)]
    pub underlying_symbol: String,
    #[serde(rename = "type", default)]
    pub contract_type: String,
    #[serde(default)]
    pub style: String,
    #[serde(default)]
    pub strike_price: String,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub close_price: Option<String>,
    #[serde(default)]
    pub ppind: Option<bool>,
}

/// Wrapper returned by `GET /v2/options/contracts`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OptionContractsResponse {
    #[serde(default)]
    pub option_contracts: Vec<OptionContract>,
    #[serde(default)]
    pub next_page_token: Option<String>,
}

/// Prediction market / Kalshi-backed event contract metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventContract {
    pub symbol: String,
    #[serde(default)]
    pub market_ticker: Option<String>,
    #[serde(default)]
    pub event_ticker: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub tradable: bool,
    #[serde(rename = "class", default)]
    pub asset_class: Option<AssetClass>,
    #[serde(default)]
    pub close_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub expiration_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub tick_size: Option<String>,
}

/// Alpaca Trading API v2 `/v2/positions` item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Position {
    #[serde(default)]
    pub asset_id: String,
    pub symbol: String,
    #[serde(default)]
    pub exchange: String,
    #[serde(default = "default_other_asset_class")]
    pub asset_class: AssetClass,
    #[serde(default)]
    pub avg_entry_price: String,
    pub qty: String,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub market_value: Option<String>,
    #[serde(default)]
    pub cost_basis: Option<String>,
    #[serde(default)]
    pub current_price: Option<String>,
    #[serde(default)]
    pub unrealized_pl: Option<String>,
    #[serde(default)]
    pub unrealized_plpc: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
}

/// Order side (`buy` or `sell`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderSide {
    Buy,
    Sell,
}

/// Order type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    Market,
    Limit,
    Stop,
    StopLimit,
    TrailingStop,
}

/// Time in force.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeInForce {
    Day,
    Gtc,
    Opg,
    Cls,
    Ioc,
    Fok,
}

/// Order class (`simple`, `bracket`, `oco`, `oto`, `mleg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderClass {
    Simple,
    Bracket,
    Oco,
    Oto,
    Mleg,
}

/// Option/order position intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionIntent {
    BuyToOpen,
    BuyToClose,
    SellToOpen,
    SellToClose,
}

/// Filter status for `GET /v2/orders`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryOrderStatus {
    Open,
    Closed,
    All,
}

impl QueryOrderStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::All => "all",
        }
    }
}

/// Take-profit leg specification for bracket orders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeProfitSpec {
    pub limit_price: String,
}

/// Stop-loss leg specification for bracket orders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopLossSpec {
    pub stop_price: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
}

/// Request payload for `POST /v2/orders`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateOrderRequest {
    pub symbol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qty: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notional: Option<String>,
    pub side: OrderSide,
    #[serde(rename = "type")]
    pub order_type: OrderType,
    pub time_in_force: TimeInForce,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extended_hours: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_class: Option<OrderClass>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_intent: Option<PositionIntent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub take_profit: Option<TakeProfitSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_loss: Option<StopLossSpec>,
    /// Client-side hint (not serialized on the wire) to force prediction-market domain validation.
    #[serde(skip)]
    pub prediction_market: bool,
}

impl CreateOrderRequest {
    /// Construct a simple equity LIMIT order request.
    pub fn equity_limit(
        symbol: impl Into<String>,
        qty: impl Into<String>,
        side: OrderSide,
        limit_price: impl Into<String>,
        time_in_force: TimeInForce,
    ) -> Self {
        Self {
            symbol: symbol.into(),
            qty: Some(qty.into()),
            notional: None,
            side,
            order_type: OrderType::Limit,
            time_in_force,
            limit_price: Some(limit_price.into()),
            stop_price: None,
            extended_hours: None,
            client_order_id: None,
            order_class: Some(OrderClass::Simple),
            position_intent: None,
            take_profit: None,
            stop_loss: None,
            prediction_market: false,
        }
    }

    /// Construct a single-leg option LIMIT order request.
    pub fn option_limit(
        occ_symbol: impl Into<String>,
        qty: u64,
        side: OrderSide,
        position_intent: PositionIntent,
        limit_price: impl Into<String>,
    ) -> Self {
        Self {
            symbol: occ_symbol.into(),
            qty: Some(qty.to_string()),
            notional: None,
            side,
            order_type: OrderType::Limit,
            time_in_force: TimeInForce::Day,
            limit_price: Some(limit_price.into()),
            stop_price: None,
            extended_hours: Some(false),
            client_order_id: None,
            order_class: Some(OrderClass::Simple),
            position_intent: Some(position_intent),
            take_profit: None,
            stop_loss: None,
            prediction_market: false,
        }
    }

    /// Construct a Kalshi-backed prediction market LIMIT order request.
    pub fn prediction_limit(
        alpaca_event_symbol: impl Into<String>,
        qty: u64,
        side: OrderSide,
        limit_price_usd: impl Into<String>,
        time_in_force: TimeInForce,
    ) -> Self {
        Self {
            symbol: alpaca_event_symbol.into(),
            qty: Some(qty.to_string()),
            notional: None,
            side,
            order_type: OrderType::Limit,
            time_in_force,
            limit_price: Some(limit_price_usd.into()),
            stop_price: None,
            extended_hours: Some(false),
            client_order_id: None,
            order_class: Some(OrderClass::Simple),
            position_intent: None,
            take_profit: None,
            stop_loss: None,
            prediction_market: true,
        }
    }

    /// Attach an idempotent `client_order_id`.
    pub fn with_client_order_id(mut self, client_order_id: impl Into<String>) -> Self {
        self.client_order_id = Some(client_order_id.into());
        self
    }

    /// Attach bracket take-profit and stop-loss legs.
    pub fn with_bracket(mut self, take_profit: TakeProfitSpec, stop_loss: StopLossSpec) -> Self {
        self.order_class = Some(OrderClass::Bracket);
        self.take_profit = Some(take_profit);
        self.stop_loss = Some(stop_loss);
        self
    }
}

/// Request payload for `PATCH /v2/orders/{order_id}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaceOrderRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qty: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_in_force: Option<TimeInForce>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<String>,
}

/// Query parameters for `GET /v2/orders`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListOrdersParams {
    pub status: QueryOrderStatus,
    pub limit: u16,
    pub after: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub direction: Option<String>,
    pub nested: bool,
    pub symbols: Vec<String>,
}

impl Default for ListOrdersParams {
    fn default() -> Self {
        Self {
            status: QueryOrderStatus::Open,
            limit: 100,
            after: None,
            until: None,
            direction: Some("desc".to_string()),
            nested: true,
            symbols: Vec::new(),
        }
    }
}

/// Alpaca Trading API v2 `/v2/orders` response item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Order {
    pub id: String,
    #[serde(default)]
    pub client_order_id: String,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub submitted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub filled_at: Option<DateTime<Utc>>,
    pub symbol: String,
    #[serde(default)]
    pub asset_class: Option<AssetClass>,
    #[serde(default)]
    pub qty: Option<String>,
    #[serde(default)]
    pub filled_qty: Option<String>,
    #[serde(default)]
    pub filled_avg_price: Option<String>,
    #[serde(default)]
    pub order_class: Option<String>,
    #[serde(rename = "type", default)]
    pub order_type: String,
    pub side: String,
    #[serde(default)]
    pub time_in_force: String,
    #[serde(default)]
    pub limit_price: Option<String>,
    #[serde(default)]
    pub stop_price: Option<String>,
    pub status: String,
    #[serde(default)]
    pub extended_hours: bool,
    #[serde(default)]
    pub position_intent: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub legs: Option<Vec<Order>>,
}

/// Alpaca Market Data v2 quote payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quote {
    #[serde(rename = "t")]
    pub timestamp: DateTime<Utc>,
    #[serde(rename = "bp")]
    pub bid_price: f64,
    #[serde(rename = "bs", default)]
    pub bid_size: f64,
    #[serde(rename = "ap")]
    pub ask_price: f64,
    #[serde(rename = "as", default)]
    pub ask_size: f64,
    #[serde(rename = "bx", default)]
    pub bid_exchange: Option<String>,
    #[serde(rename = "ax", default)]
    pub ask_exchange: Option<String>,
    #[serde(rename = "c", default)]
    pub conditions: Vec<String>,
}

/// Alpaca Market Data v2 trade payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trade {
    #[serde(rename = "t")]
    pub timestamp: DateTime<Utc>,
    #[serde(rename = "p")]
    pub price: f64,
    #[serde(rename = "s", default)]
    pub size: f64,
    #[serde(rename = "x", default)]
    pub exchange: Option<String>,
    #[serde(rename = "i", default)]
    pub id: Option<serde_json::Value>,
}

/// Alpaca Market Data v2 bar payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bar {
    #[serde(rename = "t")]
    pub timestamp: DateTime<Utc>,
    #[serde(rename = "o")]
    pub open: f64,
    #[serde(rename = "h")]
    pub high: f64,
    #[serde(rename = "l")]
    pub low: f64,
    #[serde(rename = "c")]
    pub close: f64,
    #[serde(rename = "v", default)]
    pub volume: f64,
    #[serde(rename = "n", default)]
    pub trade_count: Option<u64>,
    #[serde(rename = "vw", default)]
    pub vwap: Option<f64>,
}

/// Option Greeks returned inside option snapshots.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OptionGreeks {
    pub delta: Option<f64>,
    pub gamma: Option<f64>,
    pub theta: Option<f64>,
    pub vega: Option<f64>,
    pub rho: Option<f64>,
}

/// Alpaca Market Data v2 snapshot payload (shared across equities, options, and event contracts).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(rename = "latestTrade", default)]
    pub latest_trade: Option<Trade>,
    #[serde(rename = "latestQuote", default)]
    pub latest_quote: Option<Quote>,
    #[serde(rename = "minuteBar", default)]
    pub minute_bar: Option<Bar>,
    #[serde(rename = "dailyBar", default)]
    pub daily_bar: Option<Bar>,
    #[serde(rename = "prevDailyBar", default)]
    pub prev_daily_bar: Option<Bar>,
    #[serde(rename = "impliedVolatility", default)]
    pub implied_volatility: Option<f64>,
    #[serde(default)]
    pub greeks: Option<OptionGreeks>,
}

/// Response wrapper for `GET /v2/{asset}/quotes/latest`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LatestQuotesResponse {
    #[serde(default)]
    pub quotes: HashMap<String, Quote>,
}

/// Response wrapper for `GET /v1beta1/options/snapshots` and `GET /v2/events/snapshots`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotsResponse {
    #[serde(default)]
    pub snapshots: HashMap<String, Snapshot>,
}

/// Validated prediction-market quote with exact cent bounds (`$0.01 <= bid <= ask <= $0.99`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PredictionQuote {
    pub symbol: String,
    pub instrument_key: String,
    pub bid_cents: u32,
    pub ask_cents: u32,
    pub bid_price: f64,
    pub ask_price: f64,
    pub mid_price: f64,
    pub timestamp: DateTime<Utc>,
}
