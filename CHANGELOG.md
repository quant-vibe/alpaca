# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.0] - 2026-12-12

### Added
- Optional `http` feature (enabled by default); `--no-default-features` builds lightweight/WASM-compatible models, OCC symbol codecs, endpoint/credential validation, and order validation without pulling in `reqwest`.
- `symbols` module: canonical OCC option parsing/formatting (`parse_occ_option_symbol`, `format_occ_option_symbol`, `format_occ_option_symbol_compact`, `is_occ_option_symbol`), US share-class ticker normalization (`BRK-B` <-> `BRK.B`) preserving foreign exchange suffixes (`.L`, `.T`, `.V`, `.F`, `.S`), `to_alpaca_wire_symbol`, RFC 3986 path/query encoders, and `validate_client_order_id`.
- `validation` module: client-side fail-closed order canonicalization (`canonicalize_standard_order_request`, `canonicalize_replace_order_request`) covering `qty` XOR `notional`, order-type price geometry, `extended_hours=true` rules, and bracket/OTO/OCO directional leg checks.
- Unified Trading API v2 & Market Data v2 methods: `get_clock`, `get_option_contracts_page`, `list_fill_activities`, `submit_order_idempotent`, `get_stock_latest_quote`, `get_stock_bars`, and automatic `next_page_token` pagination with repeated-token cycle detection across bars, snapshots, and option contract chains.
- `Account::verify_health` (`PA*` paper vs live account partitioning), `Asset::is_overnight_tradable` (fail-closed `overnight_halted` check), `build_alpaca_http_client`, and pattern-based credential/header/URI/query secret redaction (`redact_secrets`, `sanitize_error_body`).
- Ambiguous HTTP 5xx/transport recovery in `submit_order` via `GET /v2/orders:by_client_order_id` when `client_order_id` is set.
- Real loopback TCP HTTP integration tests covering quotes, bars, pagination, share-class normalization, idempotent recovery, client-side validation, redirect blocking, and redaction.

## [0.1.0] - 2026-12-02

### Added
- Initial dual-licensed (`MIT OR Apache-2.0`) async Rust client (`alpaca-markets`) built on `reqwest` (`rustls-tls`, `json`, `gzip`), `serde`, `chrono`, `thiserror`, `url`, and `percent-encoding`.
- **Trading API v2**: `get_account`, `get_asset`, `get_option_contracts`, `get_prediction_contract`, `list_positions`, `get_position`, `list_orders`, `get_order`, `get_order_by_client_id`, `submit_order`, `submit_prediction_order`, `cancel_order`, `replace_order`, and `replace_prediction_order`.
- **Market Data API v2 & Options v1beta1**: `get_stock_latest_quotes`, `get_stock_snapshots`, `get_option_latest_quotes`, `get_option_snapshots`, `get_prediction_latest_quote`, and `get_prediction_snapshots`.
- **Kalshi-backed prediction market guards**:
  - Canonical `EVENT:<MARKET_TICKER>:<YES|NO>` <-> `<MARKET_TICKER>.Y|.N` codec with strict `YES`/`NO` validation.
  - Exact integer-cent `$0.01–$0.99` price validation and formatting without floating-point drift.
  - Fail-closed rejection of simultaneous opposite-side (`YES` + `NO`) positions and open buy orders in the same market.
- **Security & environment isolation**:
  - Strict paper (`paper-api.alpaca.markets`, `PK...`) vs live (`api.alpaca.markets`, `AK...`) endpoint and key isolation.
  - Explicit `ALPACA_ALLOW_LIVE_TRADING=1` opt-in guard for live mode.
  - Automatic secret redaction in `Debug` output and HTTP error snippets, HTTP redirect blocking, and path-segment traversal protection.
- Loopback mock-HTTP integration test suite, GitHub Actions cross-platform CI (`ubuntu-latest`, `ubuntu-24.04-arm`, `macos-15`) with recursive-descent SPDX permissive-license audit, and tag-triggered Release workflow.
