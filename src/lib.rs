//! `alpaca-markets`: dual-licensed (`MIT OR Apache-2.0`) async Rust client for Alpaca
//! Trading API v2 and Market Data v2 supporting US equities, options, and Kalshi-backed
//! prediction market YES/NO event contracts.

pub mod client;
pub mod config;
pub mod error;
pub mod models;
pub mod prediction;

pub use client::AlpacaClient;
pub use config::{
    validate_data_url, validate_trading_url, AlpacaClientConfig, AlpacaCredentials,
    AlpacaEnvironment, ALPACA_ALLOW_LIVE_TRADING_ENV, ALPACA_DATA_BASE_URL, ALPACA_LIVE_BASE_URL,
    ALPACA_PAPER_BASE_URL,
};
pub use error::{redact_secrets, sanitize_error_body, AlpacaError};
pub use models::{
    Account, Asset, AssetClass, Bar, CreateOrderRequest, EventContract, LatestQuotesResponse,
    ListOrdersParams, OptionContract, OptionContractsResponse, OptionGreeks, Order, OrderClass,
    OrderSide, OrderType, Position, PositionIntent, PredictionQuote, QueryOrderStatus, Quote,
    ReplaceOrderRequest, Snapshot, SnapshotsResponse, StopLossSpec, TakeProfitSpec, TimeInForce,
    Trade,
};
pub use prediction::{
    canonicalize_prediction_order_request, format_prediction_price_cents,
    validate_no_opposite_side_open_orders, validate_no_opposite_side_position,
    validate_prediction_order_request, validate_prediction_price_usd,
    validate_prediction_quote_bounds, PredictionContract, PredictionOutcome,
    MAX_PREDICTION_PRICE_CENTS, MIN_PREDICTION_PRICE_CENTS,
};
