//! Client-side fail-closed order request validation and canonicalization for equities and options.
//!
//! Available in both native (`http`) and WASM (`--no-default-features`) builds.

use crate::error::AlpacaError;
use crate::models::{
    CreateOrderRequest, OrderClass, OrderSide, OrderType, ReplaceOrderRequest, TimeInForce,
};
use crate::symbols::{is_occ_option_symbol, validate_client_order_id};

fn is_plain_unsigned_decimal(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return false;
    }
    match trimmed.split_once('.') {
        Some((whole, frac)) => {
            !whole.is_empty()
                && !frac.is_empty()
                && whole.bytes().all(|b| b.is_ascii_digit())
                && frac.bytes().all(|b| b.is_ascii_digit())
        }
        None => trimmed.bytes().all(|b| b.is_ascii_digit()),
    }
}

fn parse_positive_decimal_f64(raw: &str, label: &str) -> Result<f64, AlpacaError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AlpacaError::Validation(format!(
            "{label} must not be empty"
        )));
    }
    if !is_plain_unsigned_decimal(trimmed) {
        return Err(AlpacaError::Validation(format!(
            "{label} must be a plain unsigned decimal number (got {raw:?})"
        )));
    }
    let val = trimmed.parse::<f64>().map_err(|_| {
        AlpacaError::Validation(format!("{label} is not a valid number (got {raw:?})"))
    })?;
    if !val.is_finite() || val <= 0.0 {
        return Err(AlpacaError::Validation(format!(
            "{label} must be positive and finite (got {raw:?})"
        )));
    }
    Ok(val)
}

fn is_integral_decimal_str(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    match trimmed.split_once('.') {
        Some((w, f)) => {
            !w.is_empty()
                && !f.is_empty()
                && w.bytes().all(|b| b.is_ascii_digit())
                && f.bytes().all(|b| b == b'0')
        }
        None => trimmed.bytes().all(|b| b.is_ascii_digit()),
    }
}

/// Validate and canonicalize a non-prediction equity or option [`CreateOrderRequest`], enforcing
/// `qty` XOR `notional`, `client_order_id` bounds, order-type price requirements, extended-hours
/// LIMIT+DAY+whole-share rules, and bracket/OTO/OCO leg geometry.
pub fn canonicalize_standard_order_request(
    req: &CreateOrderRequest,
) -> Result<CreateOrderRequest, AlpacaError> {
    if req.symbol.chars().any(char::is_control) {
        return Err(AlpacaError::Validation(
            "order symbol must be non-empty and free of control characters".to_string(),
        ));
    }
    let mut norm = req.clone();
    norm.symbol = norm.symbol.trim().to_string();
    if let Some(ref mut q) = norm.qty {
        *q = q.trim().to_string();
    }
    if let Some(ref mut n) = norm.notional {
        *n = n.trim().to_string();
    }
    if let Some(ref mut lp) = norm.limit_price {
        *lp = lp.trim().to_string();
    }
    if let Some(ref mut sp) = norm.stop_price {
        *sp = sp.trim().to_string();
    }
    if let Some(ref mut tp) = norm.trail_price {
        *tp = tp.trim().to_string();
    }
    if let Some(ref mut pct) = norm.trail_percent {
        *pct = pct.trim().to_string();
    }
    if let Some(ref mut cid) = norm.client_order_id {
        *cid = validate_client_order_id(cid)?;
    }
    if let Some(ref mut tp) = norm.take_profit {
        tp.limit_price = tp.limit_price.trim().to_string();
    }
    if let Some(ref mut sl) = norm.stop_loss {
        sl.stop_price = sl.stop_price.trim().to_string();
        if let Some(ref mut sll) = sl.limit_price {
            *sll = sll.trim().to_string();
        }
    }

    let sym = norm.symbol.as_str();
    if sym.is_empty() || sym.chars().any(char::is_control) {
        return Err(AlpacaError::Validation(
            "order symbol must be non-empty and free of control characters".to_string(),
        ));
    }

    let is_option = is_occ_option_symbol(sym);
    let (has_qty, qty_is_integral) = match (&norm.qty, &norm.notional) {
        (Some(q), None) => {
            let _ = parse_positive_decimal_f64(q, "qty")?;
            (true, is_integral_decimal_str(q))
        }
        (None, Some(n)) => {
            if is_option {
                return Err(AlpacaError::Validation(
                    "notional orders are not supported for option contracts; specify integer qty"
                        .to_string(),
                ));
            }
            let _ = parse_positive_decimal_f64(n, "notional")?;
            (false, false)
        }
        (Some(_), Some(_)) => {
            return Err(AlpacaError::Validation(
                "specify either qty or notional, not both".to_string(),
            ));
        }
        (None, None) => {
            return Err(AlpacaError::Validation(
                "order requires either positive qty or positive notional".to_string(),
            ));
        }
    };
    if is_option && !qty_is_integral {
        return Err(AlpacaError::Validation(format!(
            "option order qty must be a positive whole contract count (got {:?})",
            norm.qty
        )));
    }

    let is_oco = norm.order_class == Some(OrderClass::Oco);
    let entry_lim = match norm.order_type {
        OrderType::Limit => {
            if is_oco {
                // Alpaca Trading v2 OCO exit orders use type="limit" with prices in take_profit
                // and stop_loss rather than a top-level limit_price (validate if caller passed one).
                match norm.limit_price.as_deref() {
                    Some(lim_str) => Some(parse_positive_decimal_f64(lim_str, "limit_price")?),
                    None => None,
                }
            } else {
                let lim_str = norm.limit_price.as_deref().ok_or_else(|| {
                    AlpacaError::Validation("LIMIT order requires positive limit_price".to_string())
                })?;
                Some(parse_positive_decimal_f64(lim_str, "limit_price")?)
            }
        }
        OrderType::Stop => {
            let stp_str = norm.stop_price.as_deref().ok_or_else(|| {
                AlpacaError::Validation("STOP order requires positive stop_price".to_string())
            })?;
            let _ = parse_positive_decimal_f64(stp_str, "stop_price")?;
            None
        }
        OrderType::StopLimit => {
            let stp_str = norm.stop_price.as_deref().ok_or_else(|| {
                AlpacaError::Validation("STOP_LIMIT order requires positive stop_price".to_string())
            })?;
            let lim_str = norm.limit_price.as_deref().ok_or_else(|| {
                AlpacaError::Validation(
                    "STOP_LIMIT order requires positive limit_price".to_string(),
                )
            })?;
            let stp = parse_positive_decimal_f64(stp_str, "stop_price")?;
            let lim = parse_positive_decimal_f64(lim_str, "limit_price")?;
            match norm.side {
                OrderSide::Buy if lim <= stp => {
                    return Err(AlpacaError::Validation(format!(
                        "BUY STOP_LIMIT limit_price ({lim}) must exceed stop_price ({stp})"
                    )));
                }
                OrderSide::Sell if lim >= stp => {
                    return Err(AlpacaError::Validation(format!(
                        "SELL STOP_LIMIT limit_price ({lim}) must be below stop_price ({stp})"
                    )));
                }
                _ => {}
            }
            Some(lim)
        }
        OrderType::TrailingStop => {
            match (&norm.trail_price, &norm.trail_percent) {
                (Some(tp), None) => {
                    let _ = parse_positive_decimal_f64(tp, "trail_price")?;
                }
                (None, Some(pct)) => {
                    let v = parse_positive_decimal_f64(pct, "trail_percent")?;
                    if v >= 100.0 {
                        return Err(AlpacaError::Validation(format!(
                            "trail_percent must be in (0, 100) (got {pct:?})"
                        )));
                    }
                }
                (Some(_), Some(_)) => {
                    return Err(AlpacaError::Validation(
                        "TRAILING_STOP must specify either trail_price or trail_percent, not both"
                            .to_string(),
                    ));
                }
                (None, None) => {
                    return Err(AlpacaError::Validation(
                        "TRAILING_STOP requires positive trail_price or trail_percent".to_string(),
                    ));
                }
            }
            None
        }
        OrderType::Market => None,
    };

    if norm.extended_hours == Some(true) {
        if is_option {
            return Err(AlpacaError::Validation(
                "extended_hours=true is not supported for option orders".to_string(),
            ));
        }
        if !has_qty || !qty_is_integral {
            return Err(AlpacaError::Validation(
                "extended_hours=true requires whole-share qty (notional and fractional orders are unsupported)"
                    .to_string(),
            ));
        }
        if norm.order_type != OrderType::Limit || norm.time_in_force != TimeInForce::Day {
            return Err(AlpacaError::Validation(
                "extended_hours=true requires LIMIT order_type and DAY time_in_force".to_string(),
            ));
        }
    }

    if let Some(cls) = norm.order_class {
        if matches!(cls, OrderClass::Bracket | OrderClass::Oto | OrderClass::Oco) {
            if is_option {
                return Err(AlpacaError::Validation(format!(
                    "order_class={cls:?} is not supported for single-leg option orders"
                )));
            }
            if norm.extended_hours == Some(true) {
                return Err(AlpacaError::Validation(format!(
                    "order_class={cls:?} cannot use extended_hours=true"
                )));
            }
            if !has_qty || !qty_is_integral {
                return Err(AlpacaError::Validation(format!(
                    "order_class={cls:?} requires integral whole-share qty"
                )));
            }
            if !matches!(norm.time_in_force, TimeInForce::Day | TimeInForce::Gtc) {
                return Err(AlpacaError::Validation(format!(
                    "order_class={cls:?} requires DAY or GTC time_in_force (got {:?})",
                    norm.time_in_force
                )));
            }
            if matches!(cls, OrderClass::Bracket | OrderClass::Oco) && norm.take_profit.is_none() {
                return Err(AlpacaError::Validation(format!(
                    "order_class={cls:?} requires take_profit leg"
                )));
            }
            if matches!(cls, OrderClass::Bracket | OrderClass::Oco) && norm.stop_loss.is_none() {
                return Err(AlpacaError::Validation(format!(
                    "order_class={cls:?} requires stop_loss leg"
                )));
            }
            if cls == OrderClass::Oto && norm.take_profit.is_none() && norm.stop_loss.is_none() {
                return Err(AlpacaError::Validation(
                    "order_class=Oto requires a take_profit or stop_loss leg".to_string(),
                ));
            }
            // For OCO, `req.side` IS the exit leg side; for Bracket/OTO, exit legs are opposite.
            let exit_side = if cls == OrderClass::Oco {
                norm.side
            } else {
                match norm.side {
                    OrderSide::Buy => OrderSide::Sell,
                    OrderSide::Sell => OrderSide::Buy,
                }
            };
            let tp_px = match norm.take_profit {
                Some(ref tp) => {
                    let px =
                        parse_positive_decimal_f64(&tp.limit_price, "take_profit.limit_price")?;
                    if cls != OrderClass::Oco {
                        if let Some(entry_px) = entry_lim {
                            match norm.side {
                                OrderSide::Buy if px <= entry_px => {
                                    return Err(AlpacaError::Validation(format!(
                                        "BUY take_profit ({px}) must exceed entry limit_price ({entry_px})"
                                    )));
                                }
                                OrderSide::Sell if px >= entry_px => {
                                    return Err(AlpacaError::Validation(format!(
                                        "SELL take_profit ({px}) must be below entry limit_price ({entry_px})"
                                    )));
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(px)
                }
                None => None,
            };
            let sl_px = match norm.stop_loss {
                Some(ref sl) => {
                    let px = parse_positive_decimal_f64(&sl.stop_price, "stop_loss.stop_price")?;
                    if cls != OrderClass::Oco {
                        if let Some(entry_px) = entry_lim {
                            match norm.side {
                                OrderSide::Buy if px >= entry_px => {
                                    return Err(AlpacaError::Validation(format!(
                                        "BUY stop_loss ({px}) must be below entry limit_price ({entry_px})"
                                    )));
                                }
                                OrderSide::Sell if px <= entry_px => {
                                    return Err(AlpacaError::Validation(format!(
                                        "SELL stop_loss ({px}) must exceed entry limit_price ({entry_px})"
                                    )));
                                }
                                _ => {}
                            }
                        }
                    }
                    if let Some(ref sll_str) = sl.limit_price {
                        let sll_px = parse_positive_decimal_f64(sll_str, "stop_loss.limit_price")?;
                        match exit_side {
                            OrderSide::Sell if sll_px >= px => {
                                return Err(AlpacaError::Validation(format!(
                                    "SELL exit stop_loss.limit_price ({sll_px}) must be below stop_price ({px})"
                                )));
                            }
                            OrderSide::Buy if sll_px <= px => {
                                return Err(AlpacaError::Validation(format!(
                                    "BUY exit stop_loss.limit_price ({sll_px}) must exceed stop_price ({px})"
                                )));
                            }
                            _ => {}
                        }
                    }
                    Some(px)
                }
                None => None,
            };
            if let (Some(tp), Some(sl)) = (tp_px, sl_px) {
                match exit_side {
                    OrderSide::Sell if tp <= sl => {
                        return Err(AlpacaError::Validation(format!(
                            "SELL exit take_profit ({tp}) must exceed stop_loss ({sl})"
                        )));
                    }
                    OrderSide::Buy if tp >= sl => {
                        return Err(AlpacaError::Validation(format!(
                            "BUY exit take_profit ({tp}) must be below stop_loss ({sl})"
                        )));
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(norm)
}

/// Validate and canonicalize a [`ReplaceOrderRequest`] before submitting `PATCH /v2/orders/{id}`.
pub fn canonicalize_replace_order_request(
    req: &ReplaceOrderRequest,
) -> Result<ReplaceOrderRequest, AlpacaError> {
    let mut norm = req.clone();
    if norm.qty.is_none()
        && norm.time_in_force.is_none()
        && norm.limit_price.is_none()
        && norm.stop_price.is_none()
        && norm.trail.is_none()
        && norm.client_order_id.is_none()
    {
        return Err(AlpacaError::Validation(
            "replace_order requires at least one field to update".to_string(),
        ));
    }
    if let Some(ref mut q) = norm.qty {
        *q = q.trim().to_string();
        let _ = parse_positive_decimal_f64(q, "qty")?;
    }
    if let Some(ref mut lp) = norm.limit_price {
        *lp = lp.trim().to_string();
        let _ = parse_positive_decimal_f64(lp, "limit_price")?;
    }
    if let Some(ref mut sp) = norm.stop_price {
        *sp = sp.trim().to_string();
        let _ = parse_positive_decimal_f64(sp, "stop_price")?;
    }
    if let Some(ref mut tr) = norm.trail {
        *tr = tr.trim().to_string();
        let _ = parse_positive_decimal_f64(tr, "trail")?;
    }
    if let Some(ref mut cid) = norm.client_order_id {
        *cid = validate_client_order_id(cid)?;
    }
    Ok(norm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{StopLossSpec, TakeProfitSpec};

    fn market_buy(symbol: &str, qty: Option<&str>, notional: Option<&str>) -> CreateOrderRequest {
        CreateOrderRequest {
            symbol: symbol.to_string(),
            qty: qty.map(str::to_string),
            notional: notional.map(str::to_string),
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
        }
    }

    #[test]
    fn enforces_qty_xor_notional_and_numeric_syntax() {
        // Neither qty nor notional
        assert!(canonicalize_standard_order_request(&market_buy("AAPL", None, None)).is_err());
        // Both qty and notional
        assert!(
            canonicalize_standard_order_request(&market_buy("AAPL", Some("5"), Some("500")))
                .is_err()
        );
        // Rejects zero, negative, plus-prefixed, scientific notation, underscore, non-numeric
        for bad in ["", "   ", "0", "-1", "+5", "1e2", "1_000", "NaN", "abc"] {
            assert!(
                canonicalize_standard_order_request(&market_buy("AAPL", Some(bad), None)).is_err(),
                "expected bad qty {bad:?} to fail"
            );
        }
        // Valid fractional equity qty & notional trim cleanly
        let norm_qty =
            canonicalize_standard_order_request(&market_buy(" AAPL ", Some(" 2.5 "), None))
                .expect("fractional equity qty allowed");
        assert_eq!(norm_qty.symbol, "AAPL");
        assert_eq!(norm_qty.qty.as_deref(), Some("2.5"));

        let norm_notional =
            canonicalize_standard_order_request(&market_buy("AAPL", None, Some(" 250.50 ")))
                .expect("equity notional allowed");
        assert_eq!(norm_notional.notional.as_deref(), Some("250.50"));

        // Option orders require whole contract counts and reject notional
        assert!(canonicalize_standard_order_request(&market_buy(
            "NVDA261218C00140000",
            Some("1.5"),
            None
        ))
        .is_err());
        assert!(canonicalize_standard_order_request(&market_buy(
            "NVDA261218C00140000",
            None,
            Some("500")
        ))
        .is_err());
        assert!(canonicalize_standard_order_request(&market_buy(
            "NVDA261218C00140000",
            Some("2.00"),
            None
        ))
        .is_ok());

        // Control chars in symbol or client_order_id fail closed
        assert!(
            canonicalize_standard_order_request(&market_buy("AAPL\n", Some("1"), None)).is_err()
        );
        let mut bad_cid = market_buy("AAPL", Some("1"), None);
        bad_cid.client_order_id = Some("cid\tbad".to_string());
        assert!(canonicalize_standard_order_request(&bad_cid).is_err());
    }

    #[test]
    fn enforces_order_type_price_and_directional_rules() {
        // LIMIT requires limit_price (except OCO)
        let mut lim = market_buy("AAPL", Some("5"), None);
        lim.order_type = OrderType::Limit;
        assert!(canonicalize_standard_order_request(&lim).is_err());
        lim.limit_price = Some(" 195.25 ".to_string());
        let norm = canonicalize_standard_order_request(&lim).unwrap();
        assert_eq!(norm.limit_price.as_deref(), Some("195.25"));

        // STOP requires stop_price
        let mut stp = market_buy("AAPL", Some("5"), None);
        stp.order_type = OrderType::Stop;
        assert!(canonicalize_standard_order_request(&stp).is_err());
        stp.stop_price = Some("190.00".to_string());
        assert!(canonicalize_standard_order_request(&stp).is_ok());

        // STOP_LIMIT requires both and directional ordering
        let mut sl = market_buy("AAPL", Some("5"), None);
        sl.order_type = OrderType::StopLimit;
        sl.stop_price = Some("190.00".to_string());
        sl.limit_price = Some("190.00".to_string()); // BUY must have limit > stop
        assert!(canonicalize_standard_order_request(&sl).is_err());
        sl.limit_price = Some("191.00".to_string());
        assert!(canonicalize_standard_order_request(&sl).is_ok());

        sl.side = OrderSide::Sell;
        sl.stop_price = Some("190.00".to_string());
        sl.limit_price = Some("190.50".to_string()); // SELL must have limit < stop
        assert!(canonicalize_standard_order_request(&sl).is_err());
        sl.limit_price = Some("189.50".to_string());
        assert!(canonicalize_standard_order_request(&sl).is_ok());

        // TRAILING_STOP requires trail_price XOR trail_percent in (0, 100)
        let mut ts = market_buy("AAPL", Some("5"), None);
        ts.order_type = OrderType::TrailingStop;
        assert!(canonicalize_standard_order_request(&ts).is_err());
        ts.trail_price = Some("2.50".to_string());
        ts.trail_percent = Some("1.5".to_string());
        assert!(canonicalize_standard_order_request(&ts).is_err());
        ts.trail_price = None;
        ts.trail_percent = Some("100".to_string());
        assert!(canonicalize_standard_order_request(&ts).is_err());
        ts.trail_percent = Some("2.5".to_string());
        assert!(canonicalize_standard_order_request(&ts).is_ok());
    }

    #[test]
    fn enforces_extended_hours_and_bracket_oto_oco_geometry() {
        // Extended hours requires whole-share equity LIMIT + DAY
        let mut ext = CreateOrderRequest::equity_limit(
            "AAPL",
            "10",
            OrderSide::Buy,
            "190.00",
            TimeInForce::Day,
        );
        ext.extended_hours = Some(true);
        assert!(canonicalize_standard_order_request(&ext).is_ok());

        let mut ext_gtc = ext.clone();
        ext_gtc.time_in_force = TimeInForce::Gtc;
        assert!(canonicalize_standard_order_request(&ext_gtc).is_err());

        let mut ext_frac = ext.clone();
        ext_frac.qty = Some("10.5".to_string());
        assert!(canonicalize_standard_order_request(&ext_frac).is_err());

        let mut ext_opt = ext.clone();
        ext_opt.symbol = "NVDA261218C00140000".to_string();
        assert!(canonicalize_standard_order_request(&ext_opt).is_err());

        // BUY bracket: tp > entry > sl and sell-exit sl.limit < sl.stop
        let good_buy_bracket = CreateOrderRequest::equity_limit(
            "NVDA",
            "10",
            OrderSide::Buy,
            "140.00",
            TimeInForce::Day,
        )
        .with_bracket(
            TakeProfitSpec {
                limit_price: " 155.00 ".to_string(),
            },
            StopLossSpec {
                stop_price: " 130.00 ".to_string(),
                limit_price: Some(" 129.50 ".to_string()),
            },
        );
        let norm_br = canonicalize_standard_order_request(&good_buy_bracket).unwrap();
        assert_eq!(norm_br.take_profit.unwrap().limit_price, "155.00");
        let norm_sl = norm_br.stop_loss.unwrap();
        assert_eq!(norm_sl.stop_price, "130.00");
        assert_eq!(norm_sl.limit_price.as_deref(), Some("129.50"));

        // Inverted BUY bracket legs fail closed
        let mut bad_tp = good_buy_bracket.clone();
        bad_tp.take_profit.as_mut().unwrap().limit_price = "139.00".to_string();
        assert!(canonicalize_standard_order_request(&bad_tp).is_err());

        let mut bad_sl = good_buy_bracket.clone();
        bad_sl.stop_loss.as_mut().unwrap().stop_price = "141.00".to_string();
        assert!(canonicalize_standard_order_request(&bad_sl).is_err());

        let mut bad_sl_lim = good_buy_bracket.clone();
        bad_sl_lim.stop_loss.as_mut().unwrap().limit_price = Some("130.50".to_string());
        assert!(canonicalize_standard_order_request(&bad_sl_lim).is_err());

        let mut bad_tif = good_buy_bracket.clone();
        bad_tif.time_in_force = TimeInForce::Ioc;
        assert!(canonicalize_standard_order_request(&bad_tif).is_err());

        let mut bad_ext_bracket = good_buy_bracket.clone();
        bad_ext_bracket.extended_hours = Some(true);
        assert!(canonicalize_standard_order_request(&bad_ext_bracket).is_err());

        // SELL bracket (short entry): tp < entry < sl and buy-exit sl.limit > sl.stop
        let good_sell_bracket = CreateOrderRequest::equity_limit(
            "NVDA",
            "10",
            OrderSide::Sell,
            "140.00",
            TimeInForce::Gtc,
        )
        .with_bracket(
            TakeProfitSpec {
                limit_price: "125.00".to_string(),
            },
            StopLossSpec {
                stop_price: "150.00".to_string(),
                limit_price: Some("150.50".to_string()),
            },
        );
        assert!(canonicalize_standard_order_request(&good_sell_bracket).is_ok());

        // OCO exit order omits top-level limit_price and validates tp vs sl on exit side
        let mut oco_sell = market_buy("NVDA", Some("10"), None);
        oco_sell.side = OrderSide::Sell;
        oco_sell.order_type = OrderType::Limit;
        oco_sell.order_class = Some(OrderClass::Oco);
        oco_sell.take_profit = Some(TakeProfitSpec {
            limit_price: "160.00".to_string(),
        });
        oco_sell.stop_loss = Some(StopLossSpec {
            stop_price: "120.00".to_string(),
            limit_price: Some("119.50".to_string()),
        });
        assert!(canonicalize_standard_order_request(&oco_sell).is_ok());

        let mut oco_sell_inverted = oco_sell.clone();
        oco_sell_inverted.take_profit.as_mut().unwrap().limit_price = "115.00".to_string();
        assert!(canonicalize_standard_order_request(&oco_sell_inverted).is_err());

        // OTO requires at least one leg
        let mut oto = CreateOrderRequest::equity_limit(
            "NVDA",
            "10",
            OrderSide::Buy,
            "140.00",
            TimeInForce::Day,
        );
        oto.order_class = Some(OrderClass::Oto);
        assert!(canonicalize_standard_order_request(&oto).is_err());
        oto.stop_loss = Some(StopLossSpec {
            stop_price: "130.00".to_string(),
            limit_price: None,
        });
        assert!(canonicalize_standard_order_request(&oto).is_ok());
    }

    #[test]
    fn canonicalizes_and_validates_replace_order_requests() {
        assert!(canonicalize_replace_order_request(&ReplaceOrderRequest::default()).is_err());

        let valid = canonicalize_replace_order_request(&ReplaceOrderRequest {
            qty: Some(" 15 ".to_string()),
            time_in_force: Some(TimeInForce::Gtc),
            limit_price: Some(" 142.50 ".to_string()),
            stop_price: Some(" 138.00 ".to_string()),
            trail: Some(" 1.25 ".to_string()),
            client_order_id: Some(" rep-001 ".to_string()),
        })
        .unwrap();
        assert_eq!(valid.qty.as_deref(), Some("15"));
        assert_eq!(valid.limit_price.as_deref(), Some("142.50"));
        assert_eq!(valid.stop_price.as_deref(), Some("138.00"));
        assert_eq!(valid.trail.as_deref(), Some("1.25"));
        assert_eq!(valid.client_order_id.as_deref(), Some("rep-001"));

        assert!(canonicalize_replace_order_request(&ReplaceOrderRequest {
            limit_price: Some("0".to_string()),
            ..Default::default()
        })
        .is_err());
        assert!(canonicalize_replace_order_request(&ReplaceOrderRequest {
            client_order_id: Some("   ".to_string()),
            ..Default::default()
        })
        .is_err());
    }
}
