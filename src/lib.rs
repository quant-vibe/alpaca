//! `alpaca-markets`: dual-licensed (`MIT OR Apache-2.0`) async Rust client for Alpaca
//! Trading API v2 and Market Data v2 supporting US equities, options, and Kalshi-backed
//! prediction market YES/NO event contracts.
//!
//! By default, the `http` feature is enabled and exposes the full async `AlpacaClient` backed
//! by `reqwest`. Disable default features (`default-features = false`) for lightweight / WASM
//! environments that only need typed models, OCC option & share-class symbol helpers, endpoint /
//! credential validation, and order validation.

#[cfg(feature = "http")]
pub mod client;
pub mod config;
pub mod error;
pub mod models;
pub mod prediction;
#[cfg(feature = "http")]
mod quotes;
pub mod symbols;
pub mod validation;

#[cfg(feature = "http")]
pub use client::{build_alpaca_http_client, AlpacaClient};
pub use config::{
    env_lookup, is_real_alpaca_host, validate_data_url, validate_data_url_parsed,
    validate_key_prefix, validate_trading_url, validate_trading_url_parsed, AlpacaClientConfig,
    AlpacaCredentials, AlpacaEnvironment, ALLOWED_ALPACA_HOSTS, ALPACA_ALLOW_LIVE_TRADING_ENV,
    ALPACA_DATA_BASE_URL, ALPACA_LIVE_BASE_URL, ALPACA_PAPER_BASE_URL,
};
pub use error::{
    parse_retry_after_secs, redact_secrets, sanitize_error_body, AlpacaError, MAX_ERROR_BODY_CHARS,
};
pub use models::{
    Account, Asset, AssetClass, Bar, BarsResponse, Clock, CreateOrderRequest, EventContract,
    FillActivity, LatestQuotesResponse, ListFillActivitiesParams, ListOrdersParams, OptionContract,
    OptionContractsResponse, OptionGreeks, Order, OrderClass, OrderSide, OrderType, Position,
    PositionIntent, PredictionQuote, QueryOrderStatus, Quote, ReplaceOrderRequest, Snapshot,
    SnapshotsResponse, StockBarsParams, StopLossSpec, TakeProfitSpec, TimeInForce, Trade,
};
pub use prediction::{
    canonicalize_prediction_order_request, format_prediction_price_cents,
    validate_no_opposite_side_open_orders, validate_no_opposite_side_position,
    validate_prediction_order_request, validate_prediction_price_usd,
    validate_prediction_quote_bounds, PredictionContract, PredictionOutcome,
    MAX_PREDICTION_PRICE_CENTS, MIN_PREDICTION_PRICE_CENTS,
};
pub use symbols::{
    canonicalize_equity_symbol_from_alpaca, encode_path_segment, encode_query_component,
    format_occ_option_symbol, format_occ_option_symbol_compact, is_occ_option_symbol,
    normalize_equity_symbol_for_alpaca, parse_occ_option_symbol, to_alpaca_wire_symbol,
    validate_client_order_id, ParsedOccOption, MAX_CLIENT_ORDER_ID_LEN,
};
pub use validation::{canonicalize_replace_order_request, canonicalize_standard_order_request};
