//! Typed domain models for Alpaca Trading API v2 & Market Data v2
//! (US equities, US options, and Kalshi-backed prediction market event contracts).

use crate::config::{is_real_alpaca_host, AlpacaEnvironment};
use crate::error::AlpacaError;
use crate::symbols::is_occ_option_symbol;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

/// Asset class reported by Alpaca Trading API v2.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    UsEquity,
    UsOption,
    Crypto,
    CryptoPerp,
    /// Kalshi-backed prediction market / binary event contract on Alpaca.
    EventContract,
    Other(String),
}

impl AssetClass {
    pub fn from_raw(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "us_equity" => Self::UsEquity,
            "us_option" => Self::UsOption,
            "crypto" => Self::Crypto,
            "crypto_perp" => Self::CryptoPerp,
            "event_contract" | "event" | "prediction" | "prediction_market" | "us_event" => {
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
            Self::CryptoPerp => "crypto_perp",
            Self::EventContract => "event_contract",
            Self::Other(s) => s.as_str(),
        }
    }

    #[inline]
    pub fn is_prediction(&self) -> bool {
        matches!(self, Self::EventContract)
    }
}

impl<'de> Deserialize<'de> for AssetClass {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Option::<String>::deserialize(deserializer)?.unwrap_or_default();
        Ok(Self::from_raw(&raw))
    }
}

fn de_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn de_currency<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<String>::deserialize(deserializer)? {
        Some(s) if !s.trim().is_empty() => Ok(s),
        _ => Ok(default_usd()),
    }
}

fn de_required_string_or_number<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        serde_json::Value::Null => Err(serde::de::Error::custom(
            "expected non-null string or number",
        )),
        other => Err(serde::de::Error::custom(format!(
            "expected string or number, got {other}"
        ))),
    }
}

fn de_string_or_number<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        serde_json::Value::Null => Ok(String::new()),
        other => Err(serde::de::Error::custom(format!(
            "expected string or number, got {other}"
        ))),
    }
}

fn de_opt_string_or_number<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s)),
        Some(serde_json::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected string or number, got {other}"
        ))),
    }
}

fn parse_f64_value<E: serde::de::Error>(val: serde_json::Value) -> Result<f64, E> {
    match val {
        serde_json::Value::Number(n) => n
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| E::custom("non-finite number")),
        serde_json::Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| E::custom(format!("invalid numeric string {s:?}"))),
        other => Err(E::custom(format!(
            "expected number or numeric string, got {other}"
        ))),
    }
}

fn de_f64_or_string<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    parse_f64_value(serde_json::Value::deserialize(deserializer)?)
}

fn de_opt_f64_or_string<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<serde_json::Value>::deserialize(deserializer)? {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(val) => parse_f64_value(val).map(Some),
    }
}

/// Alpaca Trading API v2 `/v2/account` response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Account {
    #[serde(default, deserialize_with = "de_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub account_number: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub status: String,
    #[serde(default = "default_usd", deserialize_with = "de_currency")]
    pub currency: String,
    #[serde(default, deserialize_with = "de_required_string_or_number")]
    pub cash: String,
    #[serde(default, deserialize_with = "de_required_string_or_number")]
    pub buying_power: String,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub non_marginable_buying_power: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub settled_cash: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub cash_withdrawable: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub unsettled_cash: Option<String>,
    #[serde(default, deserialize_with = "de_required_string_or_number")]
    pub equity: String,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub last_equity: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub portfolio_value: Option<String>,
    #[serde(default)]
    pub options_trading_level: Option<u8>,
    #[serde(default, deserialize_with = "de_null_default")]
    pub shorting_enabled: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub trading_blocked: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub account_blocked: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub transfers_blocked: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub trade_suspended_by_user: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub pattern_day_trader: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub daytrade_count: i64,
    #[serde(default, deserialize_with = "de_string_or_number")]
    pub multiplier: String,
}

impl Account {
    /// Verify fail-closed account status (`ACTIVE`), unblocked/unsuspended flags, and strict
    /// `PA*` paper vs live `account_number` partitioning.
    pub fn verify_health(
        &self,
        environment: AlpacaEnvironment,
        base_url: &str,
    ) -> Result<(), AlpacaError> {
        if !self.status.trim().eq_ignore_ascii_case("ACTIVE") {
            return Err(AlpacaError::Auth(format!(
                "Alpaca account status is {:?} (must be ACTIVE)",
                self.status
            )));
        }
        if self.account_blocked || self.trading_blocked || self.trade_suspended_by_user {
            return Err(AlpacaError::Auth(format!(
                "Alpaca account blocked or suspended (account_blocked={}, trading_blocked={}, trade_suspended_by_user={})",
                self.account_blocked, self.trading_blocked, self.trade_suspended_by_user
            )));
        }

        let acct_num = self.account_number.trim().to_ascii_uppercase();
        let real_host = is_real_alpaca_host(base_url);
        if environment.is_live() {
            if acct_num.starts_with("PA") {
                return Err(AlpacaError::LiveExecutionLocked(
                    "live Alpaca client received a paper account_number (`PA*`); aborting fail-closed"
                        .to_string(),
                ));
            }
            if real_host && acct_num.is_empty() {
                return Err(AlpacaError::Auth(
                    "live Alpaca /v2/account response missing account_number".to_string(),
                ));
            }
        } else if !acct_num.is_empty() && !acct_num.starts_with("PA") {
            return Err(AlpacaError::Auth(
                "paper Alpaca client received a non-paper account_number (expected `PA*`)"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

fn default_usd() -> String {
    "USD".to_string()
}

/// Alpaca Trading API v2 `/v2/assets/{symbol}` response.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Asset {
    #[serde(default, deserialize_with = "de_null_default")]
    pub id: String,
    #[serde(rename = "class", default = "default_other_asset_class")]
    pub asset_class: AssetClass,
    #[serde(default, deserialize_with = "de_null_default")]
    pub exchange: String,
    pub symbol: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub status: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub tradable: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub marginable: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub shortable: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub easy_to_borrow: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub fractionable: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub attributes: Vec<String>,
    #[serde(default)]
    pub overnight_tradable: Option<bool>,
}

#[derive(Deserialize)]
struct AssetWire {
    #[serde(default, deserialize_with = "de_null_default")]
    id: String,
    #[serde(rename = "class", default)]
    class_field: Option<AssetClass>,
    #[serde(rename = "asset_class", default)]
    asset_class_field: Option<AssetClass>,
    #[serde(default, deserialize_with = "de_null_default")]
    exchange: String,
    symbol: String,
    #[serde(default, deserialize_with = "de_null_default")]
    name: String,
    #[serde(default, deserialize_with = "de_null_default")]
    status: String,
    #[serde(default, deserialize_with = "de_null_default")]
    tradable: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    marginable: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    shortable: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    easy_to_borrow: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    fractionable: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    attributes: Vec<String>,
    #[serde(default)]
    overnight_tradable: Option<bool>,
}

impl<'de> Deserialize<'de> for Asset {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = AssetWire::deserialize(deserializer)?;
        Ok(Self {
            id: wire.id,
            asset_class: wire
                .class_field
                .or(wire.asset_class_field)
                .unwrap_or_else(default_other_asset_class),
            exchange: wire.exchange,
            symbol: wire.symbol,
            name: wire.name,
            status: wire.status,
            tradable: wire.tradable,
            marginable: wire.marginable,
            shortable: wire.shortable,
            easy_to_borrow: wire.easy_to_borrow,
            fractionable: wire.fractionable,
            attributes: wire.attributes,
            overnight_tradable: wire.overnight_tradable,
        })
    }
}

impl Asset {
    /// Fail-closed determination of whether this asset is eligible for overnight (24/5) trading.
    ///
    /// Returns `false` for options, non-tradable assets, or assets carrying the `overnight_halted`
    /// attribute even when `overnight_tradable` is set to `true`.
    pub fn is_overnight_tradable(&self) -> bool {
        let is_equity =
            self.asset_class == AssetClass::UsEquity && !is_occ_option_symbol(&self.symbol);
        let is_overnight_halted = self
            .attributes
            .iter()
            .any(|a| a.trim().eq_ignore_ascii_case("overnight_halted"));
        if !is_equity || !self.tradable || is_overnight_halted {
            return false;
        }
        match self.overnight_tradable {
            Some(explicit) => explicit,
            None => self
                .attributes
                .iter()
                .any(|a| a.trim().eq_ignore_ascii_case("overnight_tradable")),
        }
    }
}

fn default_other_asset_class() -> AssetClass {
    AssetClass::Other(String::new())
}

/// Alpaca Trading API v2 `/v2/clock` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clock {
    #[serde(default, deserialize_with = "de_null_default")]
    pub timestamp: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub is_open: bool,
    #[serde(default)]
    pub next_open: Option<String>,
    #[serde(default)]
    pub next_close: Option<String>,
}

/// Alpaca Trading API v2 `/v2/account/activities/FILL` activity item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FillActivity {
    #[serde(default, deserialize_with = "de_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub order_id: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub symbol: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub side: String,
    #[serde(default, deserialize_with = "de_string_or_number")]
    pub qty: String,
    #[serde(default, deserialize_with = "de_string_or_number")]
    pub price: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub transaction_time: String,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub cum_qty: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub leaves_qty: Option<String>,
    #[serde(rename = "type", default)]
    pub fill_type: Option<String>,
}

/// Query parameters for `GET /v2/account/activities/FILL`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListFillActivitiesParams {
    pub direction: Option<String>,
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
    pub after: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
}

impl Default for ListFillActivitiesParams {
    fn default() -> Self {
        Self {
            direction: Some("desc".to_string()),
            page_size: Some(100),
            page_token: None,
            after: None,
            until: None,
        }
    }
}

/// Alpaca Trading API v2 `/v2/options/contracts` item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OptionContract {
    #[serde(default, deserialize_with = "de_null_default")]
    pub id: String,
    pub symbol: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub status: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub tradable: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pub expiration_date: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub root_symbol: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub underlying_symbol: String,
    #[serde(rename = "type", default, deserialize_with = "de_null_default")]
    pub contract_type: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub style: String,
    #[serde(default, deserialize_with = "de_string_or_number")]
    pub strike_price: String,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub size: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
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
    #[serde(default, deserialize_with = "de_null_default")]
    pub name: String,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default, deserialize_with = "de_null_default")]
    pub status: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub tradable: bool,
    #[serde(rename = "class", default)]
    pub asset_class: Option<AssetClass>,
    #[serde(default)]
    pub close_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub expiration_time: Option<DateTime<Utc>>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub tick_size: Option<String>,
}

/// Alpaca Trading API v2 `/v2/positions` item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Position {
    #[serde(default, deserialize_with = "de_null_default")]
    pub asset_id: String,
    pub symbol: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub exchange: String,
    #[serde(default = "default_other_asset_class")]
    pub asset_class: AssetClass,
    #[serde(default, deserialize_with = "de_string_or_number")]
    pub avg_entry_price: String,
    #[serde(deserialize_with = "de_required_string_or_number")]
    pub qty: String,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub qty_available: Option<String>,
    #[serde(default, deserialize_with = "de_null_default")]
    pub side: String,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub market_value: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub cost_basis: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub current_price: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub unrealized_pl: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub unrealized_plpc: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
}

/// Order side (`buy` or `sell`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderSide {
    Buy,
    Sell,
}

impl OrderSide {
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Buy => "buy",
            Self::Sell => "sell",
        }
    }
}

/// Order execution type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    Market,
    Limit,
    Stop,
    StopLimit,
    TrailingStop,
}

impl OrderType {
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Market => "market",
            Self::Limit => "limit",
            Self::Stop => "stop",
            Self::StopLimit => "stop_limit",
            Self::TrailingStop => "trailing_stop",
        }
    }
}

/// Time-in-force policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeInForce {
    Day,
    Gtc,
    Opg,
    Cls,
    Ioc,
    Fok,
}

impl TimeInForce {
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Gtc => "gtc",
            Self::Opg => "opg",
            Self::Cls => "cls",
            Self::Ioc => "ioc",
            Self::Fok => "fok",
        }
    }
}

/// Order class (`simple`, `bracket`, `oco`, `oto`, `mleg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderClass {
    Simple,
    Bracket,
    Oco,
    Oto,
    Mleg,
}

impl OrderClass {
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Bracket => "bracket",
            Self::Oco => "oco",
            Self::Oto => "oto",
            Self::Mleg => "mleg",
        }
    }
}

/// Option position intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionIntent {
    BuyToOpen,
    BuyToClose,
    SellToOpen,
    SellToClose,
}

impl PositionIntent {
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BuyToOpen => "buy_to_open",
            Self::BuyToClose => "buy_to_close",
            Self::SellToOpen => "sell_to_open",
            Self::SellToClose => "sell_to_close",
        }
    }
}

/// Bracket take-profit leg specification.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TakeProfitSpec {
    pub limit_price: String,
}

/// Bracket stop-loss leg specification.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StopLossSpec {
    pub stop_price: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
}

/// Payload for `POST /v2/orders`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    pub trail_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trail_percent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extended_hours: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_class: Option<OrderClass>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub take_profit: Option<TakeProfitSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_loss: Option<StopLossSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_intent: Option<PositionIntent>,
    /// Client-side flag marking this request as a prediction market event contract order so
    /// `AlpacaClient::submit_order` enforces cent bounds (`$0.01-$0.99`), LIMIT-only
    /// semantics, and opposite-side `YES`/`NO` conflict guards. Never sent on the wire.
    #[serde(skip)]
    pub prediction_market: bool,
}

impl CreateOrderRequest {
    /// Construct a US equity limit order request.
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
            trail_price: None,
            trail_percent: None,
            extended_hours: None,
            client_order_id: None,
            order_class: Some(OrderClass::Simple),
            take_profit: None,
            stop_loss: None,
            position_intent: None,
            prediction_market: false,
        }
    }

    /// Construct a US single-leg OCC option limit order request (DAY, no extended hours).
    pub fn option_limit(
        occ_symbol: impl Into<String>,
        contracts: u64,
        side: OrderSide,
        position_intent: PositionIntent,
        limit_price: impl Into<String>,
    ) -> Self {
        Self {
            symbol: occ_symbol.into(),
            qty: Some(contracts.to_string()),
            notional: None,
            side,
            order_type: OrderType::Limit,
            time_in_force: TimeInForce::Day,
            limit_price: Some(limit_price.into()),
            stop_price: None,
            trail_price: None,
            trail_percent: None,
            extended_hours: Some(false),
            client_order_id: None,
            order_class: Some(OrderClass::Simple),
            take_profit: None,
            stop_loss: None,
            position_intent: Some(position_intent),
            prediction_market: false,
        }
    }

    /// Construct a Kalshi-backed prediction contract LIMIT order request.
    pub fn prediction_limit(
        alpaca_symbol: impl Into<String>,
        contracts: u64,
        side: OrderSide,
        limit_price_usd: impl Into<String>,
        time_in_force: TimeInForce,
    ) -> Self {
        Self {
            symbol: alpaca_symbol.into(),
            qty: Some(contracts.to_string()),
            notional: None,
            side,
            order_type: OrderType::Limit,
            time_in_force,
            limit_price: Some(limit_price_usd.into()),
            stop_price: None,
            trail_price: None,
            trail_percent: None,
            extended_hours: Some(false),
            client_order_id: None,
            order_class: Some(OrderClass::Simple),
            take_profit: None,
            stop_loss: None,
            position_intent: None,
            prediction_market: true,
        }
    }

    pub fn with_client_order_id(mut self, client_order_id: impl Into<String>) -> Self {
        self.client_order_id = Some(client_order_id.into());
        self
    }

    pub fn with_bracket(mut self, take_profit: TakeProfitSpec, stop_loss: StopLossSpec) -> Self {
        self.order_class = Some(OrderClass::Bracket);
        self.take_profit = Some(take_profit);
        self.stop_loss = Some(stop_loss);
        self
    }
}

/// Payload for `PATCH /v2/orders/{order_id}`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

/// Status filter for `GET /v2/orders`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Order {
    pub id: String,
    #[serde(default, deserialize_with = "de_null_default")]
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
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub qty: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub notional: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub filled_qty: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub filled_avg_price: Option<String>,
    #[serde(default)]
    pub order_class: Option<String>,
    #[serde(rename = "type", default, deserialize_with = "de_null_default")]
    pub order_type: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub side: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub time_in_force: String,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub limit_price: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub stop_price: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub trail_price: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    pub trail_percent: Option<String>,
    #[serde(default, deserialize_with = "de_null_default")]
    pub status: String,
    #[serde(default, deserialize_with = "de_null_default")]
    pub extended_hours: bool,
    #[serde(default)]
    pub position_intent: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub parent_order_id: Option<String>,
    #[serde(default)]
    pub replaces: Option<String>,
    #[serde(default)]
    pub replaced_by: Option<String>,
    #[serde(default)]
    pub legs: Option<Vec<Order>>,
}

#[derive(Deserialize)]
struct OrderWire {
    id: String,
    #[serde(default, deserialize_with = "de_null_default")]
    client_order_id: String,
    #[serde(default)]
    created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    submitted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    filled_at: Option<DateTime<Utc>>,
    symbol: String,
    #[serde(default)]
    asset_class: Option<AssetClass>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    qty: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    notional: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    filled_qty: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    filled_avg_price: Option<String>,
    #[serde(default)]
    order_class: Option<String>,
    // Alpaca responses commonly emit BOTH `"order_type"` and `"type"`; accept both without
    // Serde's `alias` duplicate-field error while preserving `"type"` precedence.
    #[serde(rename = "type", default, deserialize_with = "de_null_default")]
    type_field: String,
    #[serde(rename = "order_type", default, deserialize_with = "de_null_default")]
    legacy_order_type: String,
    #[serde(default, deserialize_with = "de_null_default")]
    side: String,
    #[serde(default, deserialize_with = "de_null_default")]
    time_in_force: String,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    limit_price: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    stop_price: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    trail_price: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_number")]
    trail_percent: Option<String>,
    #[serde(default, deserialize_with = "de_null_default")]
    status: String,
    #[serde(default, deserialize_with = "de_null_default")]
    extended_hours: bool,
    #[serde(default)]
    position_intent: Option<String>,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    parent_order_id: Option<String>,
    #[serde(default)]
    replaces: Option<String>,
    #[serde(default)]
    replaced_by: Option<String>,
    #[serde(default)]
    legs: Option<Vec<Order>>,
}

impl<'de> Deserialize<'de> for Order {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = OrderWire::deserialize(deserializer)?;
        let order_type = if !wire.type_field.trim().is_empty() {
            wire.type_field
        } else {
            wire.legacy_order_type
        };
        Ok(Self {
            id: wire.id,
            client_order_id: wire.client_order_id,
            created_at: wire.created_at,
            updated_at: wire.updated_at,
            submitted_at: wire.submitted_at,
            filled_at: wire.filled_at,
            symbol: wire.symbol,
            asset_class: wire.asset_class,
            qty: wire.qty,
            notional: wire.notional,
            filled_qty: wire.filled_qty,
            filled_avg_price: wire.filled_avg_price,
            order_class: wire.order_class,
            order_type,
            side: wire.side,
            time_in_force: wire.time_in_force,
            limit_price: wire.limit_price,
            stop_price: wire.stop_price,
            trail_price: wire.trail_price,
            trail_percent: wire.trail_percent,
            status: wire.status,
            extended_hours: wire.extended_hours,
            position_intent: wire.position_intent,
            outcome: wire.outcome,
            parent_order_id: wire.parent_order_id,
            replaces: wire.replaces,
            replaced_by: wire.replaced_by,
            legs: wire.legs,
        })
    }
}

/// Alpaca Market Data v2 quote payload.
#[derive(Clone, Debug, PartialEq, Serialize)]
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

#[derive(Deserialize)]
struct QuoteWire {
    #[serde(rename = "t", default)]
    t: Option<DateTime<Utc>>,
    #[serde(default)]
    timestamp: Option<DateTime<Utc>>,
    #[serde(rename = "bp", default, deserialize_with = "de_opt_f64_or_string")]
    bp: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_or_string")]
    bid_price: Option<f64>,
    #[serde(rename = "bs", default)]
    bid_size: f64,
    #[serde(rename = "ap", default, deserialize_with = "de_opt_f64_or_string")]
    ap: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_or_string")]
    ask_price: Option<f64>,
    #[serde(rename = "as", default)]
    ask_size: f64,
    #[serde(rename = "bx", default)]
    bid_exchange: Option<String>,
    #[serde(rename = "ax", default)]
    ask_exchange: Option<String>,
    #[serde(rename = "c", default)]
    conditions: Vec<String>,
}

impl<'de> Deserialize<'de> for Quote {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = QuoteWire::deserialize(deserializer)?;
        Ok(Self {
            timestamp: wire
                .t
                .or(wire.timestamp)
                .ok_or_else(|| serde::de::Error::missing_field("t"))?,
            bid_price: wire
                .bp
                .or(wire.bid_price)
                .ok_or_else(|| serde::de::Error::missing_field("bp"))?,
            bid_size: wire.bid_size,
            ask_price: wire
                .ap
                .or(wire.ask_price)
                .ok_or_else(|| serde::de::Error::missing_field("ap"))?,
            ask_size: wire.ask_size,
            bid_exchange: wire.bid_exchange,
            ask_exchange: wire.ask_exchange,
            conditions: wire.conditions,
        })
    }
}

/// Alpaca Market Data v2 trade payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trade {
    #[serde(rename = "t")]
    pub timestamp: DateTime<Utc>,
    #[serde(rename = "p", deserialize_with = "de_f64_or_string")]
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
    #[serde(rename = "o", deserialize_with = "de_f64_or_string")]
    pub open: f64,
    #[serde(rename = "h", deserialize_with = "de_f64_or_string")]
    pub high: f64,
    #[serde(rename = "l", deserialize_with = "de_f64_or_string")]
    pub low: f64,
    #[serde(rename = "c", deserialize_with = "de_f64_or_string")]
    pub close: f64,
    #[serde(rename = "v", default)]
    pub volume: f64,
    #[serde(rename = "n", default)]
    pub trade_count: Option<u64>,
    #[serde(rename = "vw", default)]
    pub vwap: Option<f64>,
}

/// Query parameters for `GET /v2/stocks/bars`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StockBarsParams {
    pub timeframe: String,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    pub limit: Option<u32>,
    pub adjustment: Option<String>,
    pub feed: Option<String>,
    pub sort: Option<String>,
}

impl StockBarsParams {
    /// Construct bar parameters with the given Alpaca timeframe (e.g. `"1Day"`, `"1Min"`, `"5Min"`, `"1Hour"`).
    pub fn new(timeframe: impl Into<String>) -> Self {
        Self {
            timeframe: timeframe.into(),
            start: None,
            end: None,
            limit: None,
            adjustment: None,
            feed: None,
            sort: None,
        }
    }
}

/// Response wrapper for `GET /v2/stocks/bars`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BarsResponse {
    #[serde(default)]
    pub bars: HashMap<String, Vec<Bar>>,
    #[serde(default)]
    pub next_page_token: Option<String>,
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

/// Response wrapper for `GET /v2/stocks/snapshots`, `GET /v1beta1/options/snapshots`, and `GET /v2/events/snapshots`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotsResponse {
    #[serde(default)]
    pub snapshots: HashMap<String, Snapshot>,
    #[serde(default)]
    pub next_page_token: Option<String>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ALPACA_LIVE_BASE_URL, ALPACA_PAPER_BASE_URL};

    #[test]
    fn account_verify_health_and_null_deserialization() {
        let raw = r#"{
            "id": "acct-1",
            "account_number": "LV123456",
            "status": "ACTIVE",
            "currency": null,
            "cash": 50000,
            "buying_power": "100000.50",
            "equity": "100000.50",
            "last_equity": "99500.00",
            "settled_cash": "50000",
            "transfers_blocked": true,
            "trade_suspended_by_user": false,
            "daytrade_count": null,
            "multiplier": 2
        }"#;
        let acct: Account = serde_json::from_str(raw).unwrap();
        assert_eq!(acct.currency, "USD");
        assert_eq!(acct.cash, "50000");
        assert_eq!(acct.daytrade_count, 0);
        assert_eq!(acct.multiplier, "2");
        assert_eq!(acct.last_equity.as_deref(), Some("99500.00"));
        assert!(acct.transfers_blocked);
        assert!(acct
            .verify_health(AlpacaEnvironment::Live, ALPACA_LIVE_BASE_URL)
            .is_ok());
        // Non-paper account_number rejected in paper mode
        assert!(acct
            .verify_health(AlpacaEnvironment::Paper, ALPACA_PAPER_BASE_URL)
            .is_err());

        // Paper account_number rejected in live mode
        let mut paper_acct = acct.clone();
        paper_acct.account_number = "PA999999".to_string();
        assert!(matches!(
            paper_acct.verify_health(AlpacaEnvironment::Live, ALPACA_LIVE_BASE_URL),
            Err(AlpacaError::LiveExecutionLocked(_))
        ));
        assert!(paper_acct
            .verify_health(AlpacaEnvironment::Paper, ALPACA_PAPER_BASE_URL)
            .is_ok());

        // Null required cash fails closed
        assert!(serde_json::from_str::<Account>(
            r#"{"id":"acct-1","cash":null,"buying_power":"100","equity":"100"}"#
        )
        .is_err());
    }

    #[test]
    fn asset_overnight_tradable_is_fail_closed() {
        let eq: Asset = serde_json::from_str(
            r#"{"symbol":"SPY","class":"us_equity","tradable":true,"attributes":["overnight_tradable"]}"#,
        )
        .unwrap();
        assert!(eq.is_overnight_tradable());

        let halted: Asset = serde_json::from_str(
            r#"{"symbol":"NVDA","class":"us_equity","tradable":true,"overnight_tradable":true,"attributes":["overnight_tradable","overnight_halted"]}"#,
        )
        .unwrap();
        assert!(!halted.is_overnight_tradable());

        let opt: Asset = serde_json::from_str(
            r#"{"symbol":"NVDA261218C00140000","class":"us_option","tradable":true,"overnight_tradable":true}"#,
        )
        .unwrap();
        assert!(!opt.is_overnight_tradable());

        // Dual class + asset_class payload must not fail with Serde duplicate-field error.
        let dual_asset: Asset = serde_json::from_str(
            r#"{"symbol":"AAPL","class":"us_equity","asset_class":"us_equity","tradable":true}"#,
        )
        .unwrap();
        assert_eq!(dual_asset.asset_class, AssetClass::UsEquity);
    }

    #[test]
    fn order_and_quote_accept_dual_alias_fields_from_live_alpaca_json() {
        // Real Alpaca /v2/orders responses include BOTH "order_type" and "type".
        let raw_orders = r#"[{
            "id":"178a8d5c-6700-4a7e-b7f8-def4fb8ef739",
            "client_order_id":"13aeec8b-1055-4d24-87cd-a405f5e023ad",
            "symbol":"TQQQ",
            "asset_class":"us_equity",
            "qty":"10",
            "order_class":"bracket",
            "order_type":"limit",
            "type":"limit",
            "side":"buy",
            "time_in_force":"day",
            "limit_price":"75.50",
            "status":"new",
            "legs":[{
                "id":"22222222-6700-4a7e-b7f8-def4fb8ef739",
                "symbol":"TQQQ",
                "order_type":"stop",
                "type":"stop",
                "side":"sell",
                "time_in_force":"gtc",
                "stop_price":"70.00",
                "status":"held"
            }]
        }]"#;
        let orders: Vec<Order> = serde_json::from_str(raw_orders).unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].order_type, "limit");
        assert_eq!(orders[0].legs.as_ref().unwrap()[0].order_type, "stop");

        let legacy_only: Order = serde_json::from_str(
            r#"{"id":"ord-2","symbol":"SPY","order_type":"market","side":"buy","time_in_force":"day","status":"filled"}"#,
        )
        .unwrap();
        assert_eq!(legacy_only.order_type, "market");

        let dual_quote: Quote = serde_json::from_str(
            r#"{"t":"2026-12-12T15:00:00Z","timestamp":"2026-12-12T15:00:00Z","bp":100.25,"bid_price":"100.25","ap":"100.30","ask_price":100.30}"#,
        )
        .unwrap();
        assert_eq!(dual_quote.bid_price, 100.25);
        assert_eq!(dual_quote.ask_price, 100.30);
    }
}
