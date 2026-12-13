//! Market Data v2 and Options v1beta1 quote, bar, and snapshot helpers for [`AlpacaClient`].

use crate::client::AlpacaClient;
use crate::error::AlpacaError;
use crate::models::{
    Bar, BarsResponse, LatestQuotesResponse, PredictionQuote, Quote, Snapshot, SnapshotsResponse,
    StockBarsParams,
};
use crate::prediction::{validate_prediction_quote_bounds, PredictionContract};
use crate::symbols::{
    canonicalize_equity_symbol_from_alpaca, encode_path_segment, normalize_equity_symbol_for_alpaca,
};
use reqwest::Method;
use std::collections::{HashMap, HashSet};

fn validate_and_join_symbols(
    symbols: &[&str],
    normalize_equity: bool,
) -> Result<String, AlpacaError> {
    let mut clean = Vec::with_capacity(symbols.len());
    for raw in symbols {
        if raw.chars().any(char::is_control) {
            return Err(AlpacaError::Validation(format!(
                "invalid symbol in market data query: {raw:?}"
            )));
        }
        let sym = if normalize_equity {
            normalize_equity_symbol_for_alpaca(raw)
        } else {
            raw.trim().to_ascii_uppercase()
        };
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

fn decode_snapshots_page(
    val: serde_json::Value,
    label: &str,
) -> Result<(HashMap<String, Snapshot>, Option<String>), AlpacaError> {
    if val.get("snapshots").is_some() {
        let wrapped: SnapshotsResponse = serde_json::from_value(val)
            .map_err(|e| AlpacaError::Parse(format!("{label} snapshots decode error: {e}")))?;
        let next = wrapped
            .next_page_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        Ok((wrapped.snapshots, next))
    } else {
        let map = serde_json::from_value::<HashMap<String, Snapshot>>(val)
            .map_err(|e| AlpacaError::Parse(format!("{label} snapshots map decode error: {e}")))?;
        Ok((map, None))
    }
}

impl AlpacaClient {
    async fn fetch_paginated_snapshots(
        &self,
        path: &str,
        base_query: &[(String, String)],
        label: &str,
    ) -> Result<HashMap<String, Snapshot>, AlpacaError> {
        const MAX_PAGES: usize = 50;
        let mut all_snaps = HashMap::new();
        let mut page_token: Option<String> = None;
        let mut seen_tokens: HashSet<String> = HashSet::new();
        for _ in 0..MAX_PAGES {
            let mut query =
                Vec::with_capacity(base_query.len() + usize::from(page_token.is_some()));
            query.extend(base_query.iter().cloned());
            if let Some(tok) = page_token.as_deref() {
                query.push(("page_token".to_string(), tok.to_string()));
            }
            let val: serde_json::Value = self
                .send_json::<serde_json::Value, ()>(
                    &self.data_base,
                    Method::GET,
                    path,
                    &query,
                    None,
                    false,
                )
                .await?;
            let (page_snaps, next_tok) = decode_snapshots_page(val, label)?;
            all_snaps.extend(page_snaps);
            match next_tok {
                Some(t) => {
                    if !seen_tokens.insert(t.clone()) {
                        return Err(AlpacaError::Parse(format!(
                            "{label} snapshots pagination returned repeated next_page_token"
                        )));
                    }
                    page_token = Some(t);
                }
                None => return Ok(all_snaps),
            }
        }
        Err(AlpacaError::Parse(format!(
            "{label} snapshots pagination exceeded {MAX_PAGES} pages with unread next_page_token"
        )))
    }

    /// Fetch latest single US equity quote (`GET /v2/stocks/{symbol}/quotes/latest`).
    ///
    /// Normalizes hyphenated share-class tickers (`BRK-B` -> `BRK.B`) on egress and accepts either
    /// the wrapped `{"quote": {...}}` payload or a bare quote object.
    pub async fn get_stock_latest_quote(
        &self,
        symbol: &str,
        feed: Option<&str>,
    ) -> Result<Quote, AlpacaError> {
        let norm = normalize_equity_symbol_for_alpaca(symbol);
        let encoded = encode_path_segment(&norm, "equity symbol")?;
        let feed_val = feed
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| self.config.equity_data_feed.clone());
        let path = format!("/v2/stocks/{encoded}/quotes/latest");
        let query = vec![("feed".to_string(), feed_val)];
        let val: serde_json::Value = self
            .send_json::<serde_json::Value, ()>(
                &self.data_base,
                Method::GET,
                &path,
                &query,
                None,
                false,
            )
            .await?;
        let quote_val = val.get("quote").cloned().unwrap_or(val);
        serde_json::from_value::<Quote>(quote_val)
            .map_err(|e| AlpacaError::Parse(format!("Invalid Alpaca stock latest quote JSON: {e}")))
    }

    /// Fetch latest US equity quotes (`GET /v2/stocks/quotes/latest`).
    ///
    /// Normalizes hyphenated share-class tickers (`BRK-B` -> `BRK.B`) on egress and
    /// canonicalizes response keys back to hyphenated format (`BRK-B`) on ingress.
    pub async fn get_stock_latest_quotes(
        &self,
        symbols: &[&str],
        feed: Option<&str>,
    ) -> Result<HashMap<String, Quote>, AlpacaError> {
        let joined = validate_and_join_symbols(symbols, true)?;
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
        Ok(resp
            .quotes
            .into_iter()
            .map(|(k, v)| (canonicalize_equity_symbol_from_alpaca(&k), v))
            .collect())
    }

    /// Fetch historical US equity bars (`GET /v2/stocks/bars`), following `next_page_token`
    /// automatically and normalizing share-class tickers (`BRK-B` <-> `BRK.B`).
    pub async fn get_stock_bars(
        &self,
        symbols: &[&str],
        params: &StockBarsParams,
    ) -> Result<HashMap<String, Vec<Bar>>, AlpacaError> {
        const MAX_PAGES: usize = 50;
        let timeframe = params.timeframe.trim();
        if timeframe.is_empty() {
            return Err(AlpacaError::Validation(
                "bars timeframe must not be empty".to_string(),
            ));
        }
        let joined = validate_and_join_symbols(symbols, true)?;
        let feed_val = params
            .feed
            .as_deref()
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| self.config.equity_data_feed.clone());
        let mut base_query = vec![
            ("symbols".to_string(), joined),
            ("timeframe".to_string(), timeframe.to_string()),
            ("feed".to_string(), feed_val),
        ];
        if let Some(start) = params.start {
            base_query.push(("start".to_string(), start.to_rfc3339()));
        }
        if let Some(end) = params.end {
            base_query.push(("end".to_string(), end.to_rfc3339()));
        }
        if let Some(limit) = params.limit {
            base_query.push(("limit".to_string(), limit.clamp(1, 10_000).to_string()));
        }
        if let Some(adj) = params
            .adjustment
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            base_query.push(("adjustment".to_string(), adj.to_string()));
        }
        if let Some(sort) = params
            .sort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            base_query.push(("sort".to_string(), sort.to_string()));
        }

        let mut merged: HashMap<String, Vec<Bar>> = HashMap::new();
        let mut page_token: Option<String> = None;
        let mut seen_tokens: HashSet<String> = HashSet::new();

        for _ in 0..MAX_PAGES {
            let mut query =
                Vec::with_capacity(base_query.len() + usize::from(page_token.is_some()));
            query.extend(base_query.iter().cloned());
            if let Some(tok) = page_token.as_deref() {
                query.push(("page_token".to_string(), tok.to_string()));
            }
            let page: BarsResponse = self
                .send_json::<BarsResponse, ()>(
                    &self.data_base,
                    Method::GET,
                    "/v2/stocks/bars",
                    &query,
                    None,
                    false,
                )
                .await?;
            for (sym, bars) in page.bars {
                let canonical = canonicalize_equity_symbol_from_alpaca(&sym);
                merged.entry(canonical).or_default().extend(bars);
            }
            match page
                .next_page_token
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
            {
                Some(tok) => {
                    if !seen_tokens.insert(tok.clone()) {
                        return Err(AlpacaError::Parse(
                            "stock bars pagination returned repeated next_page_token".to_string(),
                        ));
                    }
                    page_token = Some(tok);
                }
                None => return Ok(merged),
            }
        }
        Err(AlpacaError::Parse(format!(
            "stock bars pagination exceeded {MAX_PAGES} pages with unread next_page_token"
        )))
    }

    /// Fetch US equity snapshots (`GET /v2/stocks/snapshots`).
    ///
    /// Normalizes hyphenated share-class tickers (`BRK-B` -> `BRK.B`) on egress and
    /// canonicalizes response keys back to hyphenated format (`BRK-B`) on ingress.
    pub async fn get_stock_snapshots(
        &self,
        symbols: &[&str],
        feed: Option<&str>,
    ) -> Result<HashMap<String, Snapshot>, AlpacaError> {
        let joined = validate_and_join_symbols(symbols, true)?;
        let feed_val = feed
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| self.config.equity_data_feed.clone());
        let query = vec![
            ("symbols".to_string(), joined),
            ("feed".to_string(), feed_val),
        ];
        let raw = self
            .fetch_paginated_snapshots("/v2/stocks/snapshots", &query, "stock")
            .await?;
        Ok(raw
            .into_iter()
            .map(|(k, v)| (canonicalize_equity_symbol_from_alpaca(&k), v))
            .collect())
    }

    /// Fetch latest US option quotes (`GET /v1beta1/options/quotes/latest`).
    pub async fn get_option_latest_quotes(
        &self,
        symbols: &[&str],
        feed: Option<&str>,
    ) -> Result<HashMap<String, Quote>, AlpacaError> {
        let joined = validate_and_join_symbols(symbols, false)?;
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

    /// Fetch US option snapshots including Greeks (`GET /v1beta1/options/snapshots`), automatically
    /// following `next_page_token` so chains > 100 contracts are never silently truncated.
    pub async fn get_option_snapshots(
        &self,
        symbols: &[&str],
        feed: Option<&str>,
    ) -> Result<HashMap<String, Snapshot>, AlpacaError> {
        let joined = validate_and_join_symbols(symbols, false)?;
        let feed_val = feed
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| self.config.options_data_feed.clone());
        let query = vec![
            ("symbols".to_string(), joined),
            ("feed".to_string(), feed_val),
            ("limit".to_string(), "1000".to_string()),
        ];
        self.fetch_paginated_snapshots("/v1beta1/options/snapshots", &query, "option")
            .await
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
        self.fetch_paginated_snapshots("/v2/events/snapshots", &query, "prediction")
            .await
    }
}
