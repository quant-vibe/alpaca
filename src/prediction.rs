//! Prediction-market (Kalshi-backed YES/NO event contract) symbol codec and domain guards.
//!
//! Enforces:
//! - Strict `YES` / `NO` outcome validation.
//! - Canonical `EVENT:<MARKET_TICKER>:<YES|NO>` <-> Alpaca `<MARKET_TICKER>.Y|.N` symbol mapping.
//! - Exact `$0.01`–`$0.99` cent-aligned limit price bounds (zero floating-point drift).
//! - Rejection of simultaneous opposite-side (`YES` + `NO`) positions or open buy orders in the
//!   same market.

use crate::error::AlpacaError;
use crate::models::{
    CreateOrderRequest, Order, OrderClass, OrderSide, OrderType, Position, PositionIntent,
    TimeInForce,
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Minimum allowed prediction contract price in cents (`$0.01`).
pub const MIN_PREDICTION_PRICE_CENTS: u32 = 1;
/// Maximum allowed prediction contract price in cents (`$0.99`).
pub const MAX_PREDICTION_PRICE_CENTS: u32 = 99;

/// Binary prediction contract outcome (`YES` or `NO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum PredictionOutcome {
    Yes,
    No,
}

impl PredictionOutcome {
    /// Strictly parse `"YES"`/`"Y"` or `"NO"`/`"N"` (case-insensitive).
    pub fn parse(raw: &str) -> Result<Self, AlpacaError> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "YES" | "Y" => Ok(Self::Yes),
            "NO" | "N" => Ok(Self::No),
            other => Err(AlpacaError::Validation(format!(
                "prediction contract outcome must be YES or NO (got {other:?})"
            ))),
        }
    }

    #[inline]
    pub fn opposite(self) -> Self {
        match self {
            Self::Yes => Self::No,
            Self::No => Self::Yes,
        }
    }

    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "YES",
            Self::No => "NO",
        }
    }

    #[inline]
    pub fn alpaca_suffix(self) -> &'static str {
        match self {
            Self::Yes => ".Y",
            Self::No => ".N",
        }
    }
}

impl fmt::Display for PredictionOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validated prediction-market event contract (`market_ticker` + binary `outcome`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PredictionContract {
    pub market_ticker: String,
    pub outcome: PredictionOutcome,
}

fn is_valid_market_ticker(ticker: &str) -> bool {
    let bytes = ticker.as_bytes();
    if bytes.len() < 2 || bytes.len() > 64 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl PredictionContract {
    /// Construct and validate a prediction contract from a market ticker and outcome.
    pub fn new(
        market_ticker: impl AsRef<str>,
        outcome: PredictionOutcome,
    ) -> Result<Self, AlpacaError> {
        let ticker = market_ticker.as_ref().trim().to_ascii_uppercase();
        if !is_valid_market_ticker(&ticker) {
            return Err(AlpacaError::Validation(format!(
                "invalid prediction market ticker: {ticker:?}"
            )));
        }
        if ticker.ends_with(".Y") || ticker.ends_with(".N") {
            return Err(AlpacaError::Validation(format!(
                "market_ticker must not already contain a .Y/.N outcome suffix: {ticker:?}"
            )));
        }
        Ok(Self {
            market_ticker: ticker,
            outcome,
        })
    }

    /// Canonical event instrument key: `EVENT:<MARKET_TICKER>:<YES|NO>`.
    pub fn instrument_key(&self) -> String {
        format!("EVENT:{}:{}", self.market_ticker, self.outcome.as_str())
    }

    /// Parse a canonical `EVENT:<MARKET_TICKER>:<YES|NO>` instrument key.
    pub fn parse_instrument_key(instrument_key: &str) -> Result<Self, AlpacaError> {
        let clean = instrument_key.trim();
        let mut parts = clean.split(':');
        let prefix = parts.next().unwrap_or("");
        let ticker = parts.next().unwrap_or("");
        let outcome_raw = parts.next().unwrap_or("");
        if prefix != "EVENT" || parts.next().is_some() {
            return Err(AlpacaError::Validation(format!(
                "malformed prediction instrument_key: {instrument_key:?}"
            )));
        }
        let outcome = PredictionOutcome::parse(outcome_raw)?;
        Self::new(ticker, outcome)
    }

    /// Convert to Alpaca's binary event contract symbol (`<MARKET_TICKER>.Y` or `.N`).
    pub fn to_alpaca_symbol(&self) -> String {
        format!("{}{}", self.market_ticker, self.outcome.alpaca_suffix())
    }

    /// Parse an Alpaca event contract symbol (`<MARKET_TICKER>.Y` / `.N` or `-YES` / `-NO`)
    /// into a validated [`PredictionContract`].
    pub fn from_alpaca_symbol(raw_symbol: &str) -> Result<Self, AlpacaError> {
        let clean = raw_symbol.trim().to_ascii_uppercase();
        if let Some(base) = clean.strip_suffix(".Y") {
            return Self::new(base, PredictionOutcome::Yes);
        }
        if let Some(base) = clean.strip_suffix(".N") {
            return Self::new(base, PredictionOutcome::No);
        }
        if let Some(base) = clean.strip_suffix("-YES") {
            return Self::new(base, PredictionOutcome::Yes);
        }
        if let Some(base) = clean.strip_suffix("-NO") {
            return Self::new(base, PredictionOutcome::No);
        }
        Err(AlpacaError::Validation(format!(
            "invalid Alpaca prediction contract symbol (expected .Y/.N or -YES/-NO suffix): {raw_symbol:?}"
        )))
    }

    /// Attempt to infer a [`PredictionContract`] from a broker symbol + optional asset class.
    ///
    /// Never misclassifies explicit equities (`us_equity`), options (`us_option`), or crypto.
    pub fn detect(symbol: &str, asset_class: Option<&str>) -> Option<Self> {
        Self::detect_with_outcome(symbol, asset_class, None)
    }

    /// Attempt to infer a [`PredictionContract`] from a broker symbol, optional asset class,
    /// and optional separate outcome string (for broker payloads where `symbol` omits `.Y`/`.N`).
    pub fn detect_with_outcome(
        symbol: &str,
        asset_class: Option<&str>,
        outcome: Option<&str>,
    ) -> Option<Self> {
        let ac = asset_class.unwrap_or("").trim().to_ascii_lowercase();
        if matches!(
            ac.as_str(),
            "us_equity" | "us_option" | "crypto" | "crypto_perp"
        ) {
            return None;
        }
        let is_explicit_prediction = ac.contains("event") || ac.contains("prediction");
        if is_explicit_prediction {
            if let Ok(contract) = Self::from_alpaca_symbol(symbol) {
                return Some(contract);
            }
            if let Some(raw_out) = outcome {
                if let Ok(parsed_out) = PredictionOutcome::parse(raw_out) {
                    return Self::new(symbol, parsed_out).ok();
                }
            }
            return None;
        }
        // Infer from empty/unknown asset_class when symbol carries `.Y`/`.N` or `-YES`/`-NO`.
        let upper = symbol.trim().to_ascii_uppercase();
        if upper.ends_with(".Y")
            || upper.ends_with(".N")
            || upper.ends_with("-YES")
            || upper.ends_with("-NO")
        {
            return Self::from_alpaca_symbol(&upper).ok();
        }
        None
    }
}

/// Parse an exact USD decimal string into integer cents and enforce `$0.01 <= price <= $0.99`.
///
/// Rejects sub-cent precision (e.g. `"0.505"`), out-of-range values (`"0.00"`, `"1.00"`, `"-0.10"`),
/// and non-numeric strings without floating-point rounding drift.
pub fn validate_prediction_price_usd(raw_price: &str) -> Result<u32, AlpacaError> {
    let trimmed = raw_price.trim();
    if trimmed.is_empty() {
        return Err(AlpacaError::Validation(
            "prediction contract limit_price is required".to_string(),
        ));
    }
    if trimmed.starts_with('-') || trimmed.starts_with('+') {
        return Err(AlpacaError::Validation(format!(
            "prediction contract price must be between $0.01 and $0.99 (got {raw_price:?})"
        )));
    }

    let (whole_str, frac_str) = match trimmed.split_once('.') {
        Some((w, f)) => {
            if f.contains('.') {
                return Err(AlpacaError::Validation(format!(
                    "invalid decimal price for prediction contract: {raw_price:?}"
                )));
            }
            (w, f)
        }
        None => (trimmed, ""),
    };

    if whole_str.is_empty() && frac_str.is_empty() {
        return Err(AlpacaError::Validation(format!(
            "invalid decimal price for prediction contract: {raw_price:?}"
        )));
    }
    if !whole_str.bytes().all(|b| b.is_ascii_digit())
        || !frac_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(AlpacaError::Validation(format!(
            "non-numeric prediction contract price: {raw_price:?}"
        )));
    }

    let whole: u64 = if whole_str.is_empty() {
        0
    } else {
        whole_str.parse::<u64>().map_err(|_| {
            AlpacaError::Validation(format!(
                "prediction contract price out of range: {raw_price:?}"
            ))
        })?
    };

    // Strip insignificant trailing zeros beyond 2 decimal places (e.g. "0.5500" -> "55"),
    // while rejecting any non-zero sub-cent digit (e.g. "0.555").
    let significant_frac = frac_str.trim_end_matches('0');
    if significant_frac.len() > 2 {
        return Err(AlpacaError::Validation(format!(
            "prediction contract price must align to $0.01 cent increments (got {raw_price:?})"
        )));
    }

    let frac_cents: u64 = match significant_frac.len() {
        0 => 0,
        1 => {
            let d = significant_frac.parse::<u64>().unwrap_or(0);
            d * 10
        }
        2 => significant_frac.parse::<u64>().unwrap_or(0),
        _ => unreachable!(),
    };

    let total_cents = whole
        .checked_mul(100)
        .and_then(|v| v.checked_add(frac_cents))
        .ok_or_else(|| {
            AlpacaError::Validation(format!("prediction contract price overflow: {raw_price:?}"))
        })?;

    if total_cents < u64::from(MIN_PREDICTION_PRICE_CENTS)
        || total_cents > u64::from(MAX_PREDICTION_PRICE_CENTS)
    {
        return Err(AlpacaError::Validation(format!(
            "prediction contract price must be within [$0.01, $0.99] (got {raw_price:?})"
        )));
    }

    Ok(total_cents as u32)
}

/// Format integer cents (`1..=99`) as canonical `"0.XX"` USD string.
pub fn format_prediction_price_cents(cents: u32) -> Result<String, AlpacaError> {
    if !(MIN_PREDICTION_PRICE_CENTS..=MAX_PREDICTION_PRICE_CENTS).contains(&cents) {
        return Err(AlpacaError::Validation(format!(
            "prediction contract cents must be in 1..=99 (got {cents})"
        )));
    }
    Ok(format!("0.{cents:02}"))
}

/// Validate a floating-point market quote pair `(bid, ask)` against `$0.01 <= bid <= ask <= $0.99`.
pub fn validate_prediction_quote_bounds(
    bid: f64,
    ask: f64,
    symbol: &str,
) -> Result<(u32, u32), AlpacaError> {
    if !bid.is_finite() || !ask.is_finite() {
        return Err(AlpacaError::Parse(format!(
            "non-finite prediction quote for {symbol}: bid={bid}, ask={ask}"
        )));
    }
    if bid < 0.01 - 1e-9 || ask > 0.99 + 1e-9 || ask + 1e-9 < bid {
        return Err(AlpacaError::Validation(format!(
            "unusable prediction quote for {symbol}: bid={bid}, ask={ask} (must satisfy $0.01 <= bid <= ask <= $0.99)"
        )));
    }
    let bid_cents = (bid * 100.0).round() as u32;
    let ask_cents = (ask * 100.0).round() as u32;
    if !(MIN_PREDICTION_PRICE_CENTS..=MAX_PREDICTION_PRICE_CENTS).contains(&bid_cents)
        || !(MIN_PREDICTION_PRICE_CENTS..=MAX_PREDICTION_PRICE_CENTS).contains(&ask_cents)
        || bid_cents > ask_cents
    {
        return Err(AlpacaError::Validation(format!(
            "unusable prediction quote cents for {symbol}: bid_cents={bid_cents}, ask_cents={ask_cents}"
        )));
    }
    Ok((bid_cents, ask_cents))
}

fn parse_nonzero_qty(raw: &str) -> Result<bool, AlpacaError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AlpacaError::Parse(
            "missing or empty prediction position qty".to_string(),
        ));
    }
    let val = trimmed
        .parse::<f64>()
        .map_err(|_| AlpacaError::Parse(format!("invalid prediction position qty: {raw:?}")))?;
    if !val.is_finite() {
        return Err(AlpacaError::Parse(format!(
            "non-finite prediction position qty: {raw:?}"
        )));
    }
    Ok(val.abs() > 0.0)
}

fn parse_positive_integer_qty(raw: &str) -> Result<u64, AlpacaError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AlpacaError::Validation(
            "prediction contract order qty is required".to_string(),
        ));
    }
    let qty = trimmed.parse::<u64>().map_err(|_| {
        AlpacaError::Validation(format!(
            "prediction contract qty must be a positive integer >= 1 (got {raw:?})"
        ))
    })?;
    if qty == 0 {
        return Err(AlpacaError::Validation(
            "prediction contract qty must be >= 1".to_string(),
        ));
    }
    Ok(qty)
}

/// Reject simultaneous opposite-side (`YES` + `NO`) open positions in the same market.
pub fn validate_no_opposite_side_position(
    contract: &PredictionContract,
    existing_positions: &[Position],
) -> Result<(), AlpacaError> {
    let opposite = contract.outcome.opposite();
    for pos in existing_positions {
        let detected = PredictionContract::detect_with_outcome(
            &pos.symbol,
            Some(pos.asset_class.as_str()),
            pos.outcome.as_deref(),
        );
        if let Some(held) = detected {
            if held.market_ticker == contract.market_ticker
                && held.outcome == opposite
                && parse_nonzero_qty(&pos.qty)?
            {
                return Err(AlpacaError::Validation(format!(
                    "cannot hold simultaneous YES and NO positions in market {}: existing {} position (qty={}) conflicts with {} order",
                    contract.market_ticker,
                    opposite.as_str(),
                    pos.qty,
                    contract.outcome.as_str()
                )));
            }
        }
    }
    Ok(())
}

/// Reject open resting BUY orders on the opposite outcome (`YES` vs `NO`) in the same market.
pub fn validate_no_opposite_side_open_orders(
    contract: &PredictionContract,
    open_orders: &[Order],
) -> Result<(), AlpacaError> {
    let opposite = contract.outcome.opposite();
    for ord in open_orders {
        if !ord.side.eq_ignore_ascii_case("buy") {
            continue;
        }
        let status_lower = ord.status.trim().to_ascii_lowercase();
        if matches!(
            status_lower.as_str(),
            "filled" | "canceled" | "cancelled" | "expired" | "rejected" | "replaced"
        ) {
            continue;
        }
        let ac = ord.asset_class.as_ref().map(|c| c.as_str());
        if let Some(open_contract) =
            PredictionContract::detect_with_outcome(&ord.symbol, ac, ord.outcome.as_deref())
        {
            if open_contract.market_ticker == contract.market_ticker
                && open_contract.outcome == opposite
            {
                return Err(AlpacaError::Validation(format!(
                    "cannot submit {} order for market {} while open {} buy order {} is active",
                    contract.outcome.as_str(),
                    contract.market_ticker,
                    opposite.as_str(),
                    ord.id
                )));
            }
        }
    }
    Ok(())
}

/// Validate all prediction-market invariants on a [`CreateOrderRequest`] prior to broker submission.
pub fn validate_prediction_order_request(
    req: &CreateOrderRequest,
    existing_positions: &[Position],
    open_orders: &[Order],
) -> Result<PredictionContract, AlpacaError> {
    let contract = PredictionContract::from_alpaca_symbol(&req.symbol)?;

    if req.order_type != OrderType::Limit {
        return Err(AlpacaError::Validation(format!(
            "prediction market orders require LIMIT order type (got {:?})",
            req.order_type
        )));
    }

    if !matches!(
        req.time_in_force,
        TimeInForce::Day | TimeInForce::Gtc | TimeInForce::Ioc
    ) {
        return Err(AlpacaError::Validation(format!(
            "unsupported time_in_force {:?} for prediction market order (allowed: DAY, GTC, IOC)",
            req.time_in_force
        )));
    }

    if req.notional.is_some() {
        return Err(AlpacaError::Validation(
            "notional orders are not supported for binary prediction contracts; specify integer qty"
                .to_string(),
        ));
    }

    let raw_qty = req.qty.as_deref().ok_or_else(|| {
        AlpacaError::Validation("prediction market order requires integer qty >= 1".to_string())
    })?;
    let _qty = parse_positive_integer_qty(raw_qty)?;

    let raw_limit = req.limit_price.as_deref().ok_or_else(|| {
        AlpacaError::Validation(
            "prediction market LIMIT order requires limit_price in [$0.01, $0.99]".to_string(),
        )
    })?;
    let _cents = validate_prediction_price_usd(raw_limit)?;

    if req.extended_hours == Some(true) {
        return Err(AlpacaError::Validation(
            "extended_hours=true is not applicable to prediction market contracts".to_string(),
        ));
    }

    if req.stop_price.is_some() || req.trail_price.is_some() || req.trail_percent.is_some() {
        return Err(AlpacaError::Validation(
            "stop_price, trail_price, and trail_percent are not supported for LIMIT-only prediction market contracts"
                .to_string(),
        ));
    }

    if matches!(
        req.order_class,
        Some(OrderClass::Bracket | OrderClass::Oco | OrderClass::Oto | OrderClass::Mleg)
    ) || req.take_profit.is_some()
        || req.stop_loss.is_some()
    {
        return Err(AlpacaError::Validation(
            "native bracket/multi-leg order classes are not supported for prediction market contracts"
                .to_string(),
        ));
    }

    if req.position_intent == Some(PositionIntent::SellToOpen) {
        return Err(AlpacaError::Validation(
            "shorting (sell_to_open) is not supported for prediction market contracts".to_string(),
        ));
    }

    if req.side == OrderSide::Buy {
        validate_no_opposite_side_position(&contract, existing_positions)?;
        validate_no_opposite_side_open_orders(&contract, open_orders)?;
    }

    Ok(contract)
}

/// Validate a prediction order request and return a canonicalized copy (`.Y`/`.N` uppercase symbol,
/// canonical `"0.XX"` USD limit price, trimmed integer `qty`, `extended_hours = Some(false)`).
pub fn canonicalize_prediction_order_request(
    req: &CreateOrderRequest,
    existing_positions: &[Position],
    open_orders: &[Order],
) -> Result<(PredictionContract, CreateOrderRequest), AlpacaError> {
    let contract = validate_prediction_order_request(req, existing_positions, open_orders)?;
    let qty = parse_positive_integer_qty(req.qty.as_deref().unwrap_or(""))?;
    let cents = validate_prediction_price_usd(req.limit_price.as_deref().unwrap_or(""))?;
    let mut normalized = req.clone();
    normalized.symbol = contract.to_alpaca_symbol();
    normalized.qty = Some(qty.to_string());
    normalized.limit_price = Some(format_prediction_price_cents(cents)?);
    normalized.extended_hours = Some(false);
    normalized.order_class = Some(OrderClass::Simple);
    Ok((contract, normalized))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::AssetClass;

    #[test]
    fn prediction_contract_round_trip_and_outcome_validation() {
        let c = PredictionContract::parse_instrument_key("EVENT:KXFED-26DEC-T4.25:YES").unwrap();
        assert_eq!(c.market_ticker, "KXFED-26DEC-T4.25");
        assert_eq!(c.outcome, PredictionOutcome::Yes);
        assert_eq!(c.to_alpaca_symbol(), "KXFED-26DEC-T4.25.Y");
        assert_eq!(c.instrument_key(), "EVENT:KXFED-26DEC-T4.25:YES");

        let parsed = PredictionContract::from_alpaca_symbol("KXFED-26DEC-T4.25.N").unwrap();
        assert_eq!(parsed.outcome, PredictionOutcome::No);
        assert_eq!(parsed.instrument_key(), "EVENT:KXFED-26DEC-T4.25:NO");

        assert!(PredictionOutcome::parse("MAYBE").is_err());
        assert!(PredictionContract::parse_instrument_key("EVENT:KXFED-26DEC:MAYBE").is_err());
        assert!(PredictionContract::from_alpaca_symbol("AAPL").is_err());
        assert!(PredictionContract::new("KXFED.Y", PredictionOutcome::Yes).is_err());
        assert!(PredictionContract::from_alpaca_symbol("KXFED.Y.Y").is_err());

        // Dash-suffix detection with empty asset_class must not bypass guards, while explicit equity stays None
        assert_eq!(
            PredictionContract::detect("KXFED-26DEC-T4.25-NO", None)
                .unwrap()
                .instrument_key(),
            "EVENT:KXFED-26DEC-T4.25:NO"
        );
        assert!(PredictionContract::detect("KXFED-26DEC-T4.25-NO", Some("us_equity")).is_none());
        assert_eq!(
            PredictionContract::detect_with_outcome(
                "KXFED-26DEC-T4.25",
                Some("event_contract"),
                Some("YES")
            )
            .unwrap()
            .instrument_key(),
            "EVENT:KXFED-26DEC-T4.25:YES"
        );
    }

    #[test]
    fn enforces_exact_price_bounds_and_cent_increment() {
        assert_eq!(validate_prediction_price_usd("0.01").unwrap(), 1);
        assert_eq!(validate_prediction_price_usd("0.5").unwrap(), 50);
        assert_eq!(validate_prediction_price_usd("0.55").unwrap(), 55);
        assert_eq!(validate_prediction_price_usd("0.5500").unwrap(), 55);
        assert_eq!(validate_prediction_price_usd("0.99").unwrap(), 99);
        assert_eq!(format_prediction_price_cents(5).unwrap(), "0.05");

        // Boundary rejections
        assert!(validate_prediction_price_usd("0.00").is_err());
        assert!(validate_prediction_price_usd("0").is_err());
        assert!(validate_prediction_price_usd("0.009").is_err());
        assert!(validate_prediction_price_usd("1.00").is_err());
        assert!(validate_prediction_price_usd("1.01").is_err());
        assert!(validate_prediction_price_usd("-0.25").is_err());
        assert!(validate_prediction_price_usd("0.505").is_err());
        assert!(validate_prediction_price_usd("NaN").is_err());
    }

    #[test]
    fn rejects_simultaneous_yes_and_no_positions_in_same_market() {
        let held_yes = Position {
            asset_id: "a1".to_string(),
            symbol: "KXFED-26DEC-T4.25.Y".to_string(),
            exchange: "KALSHI".to_string(),
            asset_class: AssetClass::EventContract,
            avg_entry_price: "0.55".to_string(),
            qty: "10".to_string(),
            qty_available: None,
            side: "long".to_string(),
            market_value: Some("5.50".to_string()),
            cost_basis: Some("5.50".to_string()),
            current_price: Some("0.55".to_string()),
            unrealized_pl: Some("0.00".to_string()),
            unrealized_plpc: None,
            outcome: Some("YES".to_string()),
        };

        let buy_no = CreateOrderRequest::prediction_limit(
            "KXFED-26DEC-T4.25.N",
            5,
            OrderSide::Buy,
            "0.45",
            TimeInForce::Day,
        );
        let err = validate_prediction_order_request(&buy_no, std::slice::from_ref(&held_yes), &[])
            .unwrap_err();
        assert!(matches!(err, AlpacaError::Validation(_)));
        assert!(err.to_string().contains("simultaneous YES and NO"));

        // Adding to the SAME side (YES) is allowed
        let buy_more_yes = CreateOrderRequest::prediction_limit(
            "KXFED-26DEC-T4.25.Y",
            5,
            OrderSide::Buy,
            "0.56",
            TimeInForce::Day,
        );
        assert!(validate_prediction_order_request(
            &buy_more_yes,
            std::slice::from_ref(&held_yes),
            &[]
        )
        .is_ok());

        // Buying NO in a DIFFERENT market is allowed
        let buy_other_no = CreateOrderRequest::prediction_limit(
            "KXCPI-26DEC-T3.0.N",
            5,
            OrderSide::Buy,
            "0.40",
            TimeInForce::Day,
        );
        assert!(validate_prediction_order_request(&buy_other_no, &[held_yes], &[]).is_ok());

        // Disallow non-Simple order_class, stop_price, and SellToOpen on prediction contracts
        let mut bracket_pred = buy_other_no.clone();
        bracket_pred.order_class = Some(OrderClass::Bracket);
        assert!(validate_prediction_order_request(&bracket_pred, &[], &[]).is_err());

        let mut stop_pred = buy_other_no.clone();
        stop_pred.stop_price = Some("0.35".to_string());
        assert!(validate_prediction_order_request(&stop_pred, &[], &[]).is_err());

        let mut short_pred = buy_other_no.clone();
        short_pred.position_intent = Some(PositionIntent::SellToOpen);
        assert!(validate_prediction_order_request(&short_pred, &[], &[]).is_err());

        // Open order with separate outcome field blocks opposite-side buy
        let open_no_separate = Order {
            id: "ord-sep-no".to_string(),
            client_order_id: "cid-sep-no".to_string(),
            created_at: None,
            updated_at: None,
            submitted_at: None,
            filled_at: None,
            symbol: "KXCPI-26DEC-T3.0".to_string(),
            asset_class: Some(AssetClass::EventContract),
            qty: Some("5".to_string()),
            notional: None,
            filled_qty: Some("0".to_string()),
            filled_avg_price: None,
            order_class: Some("simple".to_string()),
            order_type: "limit".to_string(),
            side: "buy".to_string(),
            time_in_force: "day".to_string(),
            limit_price: Some("0.40".to_string()),
            stop_price: None,
            trail_price: None,
            trail_percent: None,
            status: "new".to_string(),
            extended_hours: false,
            position_intent: None,
            outcome: Some("NO".to_string()),
            parent_order_id: None,
            replaces: None,
            replaced_by: None,
            legs: None,
        };
        let buy_cpi_yes = CreateOrderRequest::prediction_limit(
            "KXCPI-26DEC-T3.0.Y",
            5,
            OrderSide::Buy,
            "0.60",
            TimeInForce::Day,
        );
        assert!(validate_prediction_order_request(&buy_cpi_yes, &[], &[open_no_separate]).is_err());

        // Malformed or empty opposite-side qty fails closed with Parse error instead of skipping
        let bad_pos = Position {
            asset_id: "a2".to_string(),
            symbol: "KXCPI-26DEC-T3.0.N".to_string(),
            exchange: "KALSHI".to_string(),
            asset_class: AssetClass::EventContract,
            avg_entry_price: "0.40".to_string(),
            qty: "not-a-number".to_string(),
            qty_available: None,
            side: "long".to_string(),
            market_value: None,
            cost_basis: None,
            current_price: None,
            unrealized_pl: None,
            unrealized_plpc: None,
            outcome: Some("NO".to_string()),
        };
        assert!(matches!(
            validate_prediction_order_request(&buy_cpi_yes, &[bad_pos], &[]),
            Err(AlpacaError::Parse(_))
        ));

        let empty_pos = Position {
            asset_id: "a3".to_string(),
            symbol: "KXCPI-26DEC-T3.0.N".to_string(),
            exchange: "KALSHI".to_string(),
            asset_class: AssetClass::EventContract,
            avg_entry_price: "0.40".to_string(),
            qty: "   ".to_string(),
            qty_available: None,
            side: "long".to_string(),
            market_value: None,
            cost_basis: None,
            current_price: None,
            unrealized_pl: None,
            unrealized_plpc: None,
            outcome: Some("NO".to_string()),
        };
        assert!(matches!(
            validate_prediction_order_request(&buy_cpi_yes, &[empty_pos], &[]),
            Err(AlpacaError::Parse(_))
        ));
        assert!(
            serde_json::from_str::<Position>(r#"{"symbol":"KXCPI-26DEC-T3.0.N","qty":null}"#)
                .is_err()
        );
    }
}
