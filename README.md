# alpaca-markets

[![CI](https://github.com/quant-vibe/alpaca/actions/workflows/ci.yml/badge.svg)](https://github.com/quant-vibe/alpaca/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

A permissive-licensed (`MIT OR Apache-2.0`) async Rust client for the **Alpaca Trading API v2** and **Alpaca Market Data API v2**, supporting:

- **US Equities** — account/positions/orders, limit & bracket orders, order replacement/cancellation, latest quotes, and snapshots (`/v2/stocks/*`).
- **US Options** — option contract discovery (`/v2/options/contracts`), single-leg option orders with explicit `PositionIntent`, latest quotes, and snapshots with implied volatility & Greeks (`/v1beta1/options/*`).
- **Kalshi-Backed Prediction Market Event Contracts** — binary `YES`/`NO` event contract metadata, quotes & snapshots (`/v2/events/*`), exact `$0.01–$0.99` cent-aligned price validation without floating-point drift, and automatic fail-closed rejection of simultaneous opposite-side (`YES` + `NO`) positions or resting buy orders in the same market.
- **Strict Paper / Live Isolation** — fail-closed `PK`/`AK` credential prefix validation, strict HTTPS host allowlists (`paper-api.alpaca.markets`, `api.alpaca.markets`, `data.alpaca.markets`), explicit `ALPACA_ALLOW_LIVE_TRADING=1` unlock gate for live trading, redirect blocking, and automatic secret redaction in error messages and `Debug` output.

## Installation

Add `alpaca-markets` to your `Cargo.toml`:

```toml
[dependencies]
alpaca-markets = { git = "https://github.com/quant-vibe/alpaca", tag = "v0.2.0" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Disable default features (`default-features = false`) for lightweight / WASM builds that only need typed models, OCC/share-class symbol codecs (`symbols`), endpoint/credential validation (`config`), and order validation (`validation`) without `reqwest`.

## Environment Variables

Paper and live credentials are strictly separated:

| Variable | Mode | Purpose |
| --- | --- | --- |
| `ALPACA_PAPER_API_KEY` | Paper | Paper API key (`PK...`; `AK...` keys are rejected in paper mode) |
| `ALPACA_PAPER_SECRET_KEY` | Paper | Paper API secret |
| `ALPACA_LIVE_API_KEY` | Live | Live API key (`AK...`; `PK...` keys are rejected in live mode) |
| `ALPACA_LIVE_SECRET_KEY` | Live | Live API secret |
| `ALPACA_ALLOW_LIVE_TRADING` | Live | Must be set to `"1"` to unlock live trading via `from_env` |
| `ALPACA_EQUITY_DATA_FEED` | Both | Optional equity feed (`iex` default, or `sip`) |
| `ALPACA_OPTIONS_DATA_FEED` | Both | Optional options feed (`indicative` default, or `opra`) |

## Usage Examples

### 1. US Equities — Quotes & Bracket Order

```rust,no_run
use alpaca_markets::{
    AlpacaClient, AlpacaEnvironment, CreateOrderRequest, OrderSide, StopLossSpec, TakeProfitSpec,
    TimeInForce,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = AlpacaClient::from_env(AlpacaEnvironment::Paper, None)?;

    let account = client.get_account().await?;
    println!("Cash: {} USD, Buying Power: {} USD", account.cash, account.buying_power);

    let quotes = client.get_stock_latest_quotes(&["AAPL", "MSFT"], None).await?;
    if let Some(q) = quotes.get("AAPL") {
        println!("AAPL bid={} ask={}", q.bid_price, q.ask_price);
    }

    let order_req = CreateOrderRequest::equity_limit(
        "AAPL",
        "10",
        OrderSide::Buy,
        "190.00",
        TimeInForce::Day,
    )
    .with_client_order_id("eq-aapl-001")
    .with_bracket(
        TakeProfitSpec {
            limit_price: "210.00".to_string(),
        },
        StopLossSpec {
            stop_price: "180.00".to_string(),
            limit_price: Some("179.50".to_string()),
        },
    );

    let order = client.submit_order(&order_req).await?;
    println!("Submitted equity order {} (status={})", order.id, order.status);
    Ok(())
}
```

### 2. US Options — Contract Discovery, Greeks Snapshot & Order

```rust,no_run
use alpaca_markets::{
    AlpacaClient, AlpacaEnvironment, CreateOrderRequest, OrderSide, PositionIntent,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = AlpacaClient::from_env(AlpacaEnvironment::Paper, None)?;

    let chain = client
        .get_option_contracts(&["AAPL"], Some("2026-12-18"), Some("call"), Some(10))
        .await?;
    println!("Found {} contracts", chain.option_contracts.len());

    let occ = "AAPL261218C00200000";
    let snaps = client.get_option_snapshots(&[occ], None).await?;
    if let Some(snap) = snaps.get(occ) {
        if let Some(greeks) = &snap.greeks {
            println!("{} delta={:?} iv={:?}", occ, greeks.delta, snap.implied_volatility);
        }
    }

    let opt_req = CreateOrderRequest::option_limit(
        occ,
        2,
        OrderSide::Buy,
        PositionIntent::BuyToOpen,
        "5.25",
    )
    .with_client_order_id("opt-aapl-001");

    let order = client.submit_order(&opt_req).await?;
    println!("Submitted option order {}", order.id);
    Ok(())
}
```

### 3. Prediction Markets — Kalshi-Backed `YES`/`NO` Event Contracts

```rust,no_run
use alpaca_markets::{
    AlpacaClient, AlpacaEnvironment, OrderSide, PredictionContract, PredictionOutcome,
    ReplaceOrderRequest, TimeInForce,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = AlpacaClient::from_env(AlpacaEnvironment::Paper, None)?;

    let contract = PredictionContract::new("KXFED-26DEC-T4.25", PredictionOutcome::Yes)?;
    assert_eq!(contract.to_alpaca_symbol(), "KXFED-26DEC-T4.25.Y");
    assert_eq!(contract.instrument_key(), "EVENT:KXFED-26DEC-T4.25:YES");

    // Enforces fail-closed $0.01 <= bid <= ask <= $0.99 bounds
    let quote = client.get_prediction_latest_quote(&contract).await?;
    println!(
        "{} bid={}c ask={}c mid={:.2}",
        quote.symbol, quote.bid_cents, quote.ask_cents, quote.mid_price
    );

    // Enforces LIMIT-only, integer qty >= 1, cent-aligned [$0.01, $0.99],
    // and rejects opposite-side YES+NO positions or resting buy orders
    let order = client
        .submit_prediction_order(
            &contract,
            OrderSide::Buy,
            10,
            "0.55",
            TimeInForce::Day,
            Some("pred-fed-001".to_string()),
        )
        .await?;

    // Validated prediction-market order replacement
    let replaced = client
        .replace_prediction_order(
            &order.id,
            &ReplaceOrderRequest {
                limit_price: Some("0.56".to_string()),
                ..Default::default()
            },
        )
        .await?;
    println!("Replaced prediction order -> {}", replaced.id);
    Ok(())
}
```

## Development & Testing

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
```

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option.
