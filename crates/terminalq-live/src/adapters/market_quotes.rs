//! Independently authored, read-only, closed-schema Market Quote and 1-year
//! split-adjusted OHLCV adapter (PRD R008 / D001 / D007).
//!
//! Guarantees:
//! - Strictly read-only `GET` over [`BoundedHttpClient`] (`rustls`, no redirects,
//!   bounded timeouts/retries, byte caps, credential-free diagnostics).
//! - Auth-partitioned revocation-aware caching via [`AuthPartitionedCache`].
//! - Closed-schema JSON parsing (`#[serde(deny_unknown_fields)]` plus duplicate
//!   JSON key rejection, finite positive price checks, ISO currency checks,
//!   explicit `split_adjusted == true`, and symbol match verification).
//! - Explicit `stale` / `unavailable` degradation on staleness, upstream faults,
//!   or schema drift—never inventing prices or substituting synthetic holdings.
//! - Optional secondary quote provider support for cross-provider conflict
//!   comparison without mixing provider identities or cache partitions.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use terminalq_finance::EvidenceSourceKind;
use thiserror::Error;

use crate::adapters::{
    AdapterRequestContext, EvidenceCacheStatus, EvidenceEnvelope, EvidenceFreshnessStatus,
    LiveProviderKind, deterministic_evidence_id,
};
use crate::cache::{
    AdapterCacheKey, AuthPartitionedCache, CacheError, CacheLookup, DEFAULT_MAX_CACHE_ENTRIES,
    RevocationBus, RevocationReason, validate_provider_id,
};
use crate::http_client::{
    BoundedHttpClient, ReadOnlyRequest, canonicalize_sanitized_query, sanitize_url_locator,
    validate_request_url,
};
use crate::portfolio_ingest::{reject_duplicate_json_keys, validate_symbol};

/// Default primary provider identifier matching `contracts/examples/provider-status.json`.
pub const DEFAULT_MARKET_QUOTES_PROVIDER_ID: &str = "market_quotes";

/// Default quote freshness window (15 minutes).
pub const DEFAULT_QUOTE_FRESHNESS_WINDOW: Duration = Duration::from_secs(15 * 60);

/// Default 1-year daily OHLCV freshness window (36 hours to accommodate daily closes).
pub const DEFAULT_OHLCV_FRESHNESS_WINDOW: Duration = Duration::from_secs(36 * 60 * 60);

/// Default fresh cache TTL for live quotes (60 seconds).
pub const DEFAULT_QUOTE_CACHE_TTL: Duration = Duration::from_secs(60);

/// Default fresh cache TTL for 1-year OHLCV bars (1 hour).
pub const DEFAULT_OHLCV_CACHE_TTL: Duration = Duration::from_secs(60 * 60);

/// Allowed future clock skew for provider observation timestamps (5 minutes).
const MAX_FUTURE_CLOCK_SKEW_SECS: i64 = 300;

/// Hard upper bound on daily bars in a 1-year OHLCV response.
const MAX_OHLCV_1Y_BARS: usize = 400;

/// Supported ISO 4217 3-letter uppercase currency codes (aligned with `portfolio_ingest`).
const VALID_ISO_CURRENCIES: &[&str] = &[
    "AED", "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "ILS",
    "INR", "JPY", "KRW", "MXN", "NOK", "NZD", "PLN", "SAR", "SEK", "SGD", "TRY", "TWD", "USD",
    "ZAR",
];

/// Brokered per-provider authentication material supplied explicitly by the caller
/// (never loaded from ambient `*_API_KEY` environment variables).
#[derive(Clone, PartialEq, Eq)]
pub enum ProviderAuth {
    None,
    /// Authentication header (for example `Authorization: Bearer ...` or `X-Api-Key`).
    Header {
        name: String,
        value: String,
    },
    /// Sensitive query parameter sent only on the wire and stripped from locators/queries.
    QueryParam {
        name: String,
        value: String,
    },
}

impl fmt::Debug for ProviderAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("ProviderAuth::None"),
            Self::Header { name, .. } => f
                .debug_struct("ProviderAuth::Header")
                .field("name", name)
                .field("value", &"<redacted>")
                .finish(),
            Self::QueryParam { name, .. } => f
                .debug_struct("ProviderAuth::QueryParam")
                .field("name", name)
                .field("value", &"<redacted>")
                .finish(),
        }
    }
}

/// Endpoint and freshness configuration for one read-only Market Quote / OHLCV provider.
#[derive(Debug, Clone)]
pub struct MarketQuotesProviderConfig {
    /// Stable lowercase provider identifier (`^[a-z][a-z0-9_.-]{0,63}$`).
    pub provider_id: String,
    /// Safe human-readable source name attached to emitted [`EvidenceEnvelope`] items.
    pub source_name: String,
    /// Base URL without trailing slash (for example `https://quotes.example.test` or
    /// `http://127.0.0.1:41234` for loopback tests).
    pub base_url: String,
    /// Path appended to `base_url` for quote queries (default `/v1/quote`).
    pub quote_path: String,
    /// Path appended to `base_url` for 1y split-adjusted OHLCV queries (default `/v1/ohlcv`).
    pub ohlcv_path: String,
    /// Optional brokered authentication material (never read from ambient env vars).
    pub auth: ProviderAuth,
    /// Freshness window beyond which valid quotes degrade to `stale`.
    pub quote_freshness_window: Duration,
    /// Freshness window beyond which valid 1y OHLCV payloads degrade to `stale`.
    pub ohlcv_freshness_window: Duration,
    /// Fresh cache TTL for valid quotes.
    pub quote_cache_ttl: Duration,
    /// Fresh cache TTL for valid 1y OHLCV payloads.
    pub ohlcv_cache_ttl: Duration,
    /// Optional stale-cache grace window used exclusively as explicit `stale_cache`
    /// fallback on transient upstream outages (never on revocation or schema drift).
    pub stale_cache_ttl: Option<Duration>,
}

impl MarketQuotesProviderConfig {
    /// Constructs a validated provider configuration with safe defaults.
    pub fn new(
        provider_id: impl Into<String>,
        source_name: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            source_name: source_name.into(),
            base_url: base_url.into(),
            quote_path: "/v1/quote".to_string(),
            ohlcv_path: "/v1/ohlcv".to_string(),
            auth: ProviderAuth::None,
            quote_freshness_window: DEFAULT_QUOTE_FRESHNESS_WINDOW,
            ohlcv_freshness_window: DEFAULT_OHLCV_FRESHNESS_WINDOW,
            quote_cache_ttl: DEFAULT_QUOTE_CACHE_TTL,
            ohlcv_cache_ttl: DEFAULT_OHLCV_CACHE_TTL,
            stale_cache_ttl: None,
        }
    }

    fn validate(
        &self,
        allow_loopback_http: bool,
    ) -> Result<ValidatedProviderEndpoint, MarketQuoteError> {
        let provider_id = validate_provider_id(self.provider_id.clone()).map_err(|_| {
            MarketQuoteError::InvalidConfig {
                reason: "invalid provider_id",
            }
        })?;
        let source_name = self.source_name.trim().to_string();
        if source_name.is_empty() || source_name.len() > 120 {
            return Err(MarketQuoteError::InvalidConfig {
                reason: "source_name must be 1..=120 non-blank characters",
            });
        }
        if self.quote_freshness_window.is_zero()
            || self.ohlcv_freshness_window.is_zero()
            || self.quote_cache_ttl.is_zero()
            || self.ohlcv_cache_ttl.is_zero()
        {
            return Err(MarketQuoteError::InvalidConfig {
                reason: "freshness windows and cache TTLs must be positive",
            });
        }
        if let Some(st) = self.stale_cache_ttl
            && st.is_zero()
        {
            return Err(MarketQuoteError::InvalidConfig {
                reason: "stale_cache_ttl when set must be positive",
            });
        }

        let quote_url = join_endpoint_url(&self.base_url, &self.quote_path)?;
        let ohlcv_url = join_endpoint_url(&self.base_url, &self.ohlcv_path)?;
        let parsed_quote = validate_request_url(&quote_url, allow_loopback_http).map_err(|_| {
            MarketQuoteError::InvalidConfig {
                reason: "quote endpoint URL violates transport security policy",
            }
        })?;
        let parsed_ohlcv = validate_request_url(&ohlcv_url, allow_loopback_http).map_err(|_| {
            MarketQuoteError::InvalidConfig {
                reason: "ohlcv endpoint URL violates transport security policy",
            }
        })?;

        Ok(ValidatedProviderEndpoint {
            provider_id,
            source_name,
            quote_url,
            quote_locator: sanitize_url_locator(&parsed_quote),
            ohlcv_url,
            ohlcv_locator: sanitize_url_locator(&parsed_ohlcv),
            auth: self.auth.clone(),
            quote_freshness_window: self.quote_freshness_window,
            ohlcv_freshness_window: self.ohlcv_freshness_window,
            quote_cache_ttl: self.quote_cache_ttl,
            ohlcv_cache_ttl: self.ohlcv_cache_ttl,
            stale_cache_ttl: self.stale_cache_ttl,
        })
    }
}

#[derive(Clone)]
struct ValidatedProviderEndpoint {
    provider_id: String,
    source_name: String,
    quote_url: String,
    quote_locator: String,
    ohlcv_url: String,
    ohlcv_locator: String,
    auth: ProviderAuth,
    quote_freshness_window: Duration,
    ohlcv_freshness_window: Duration,
    quote_cache_ttl: Duration,
    ohlcv_cache_ttl: Duration,
    stale_cache_ttl: Option<Duration>,
}

/// Validated live market quote observation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketQuote {
    pub symbol: String,
    pub currency: String,
    pub price: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_close: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_open: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_high: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_low: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_state: Option<String>,
    pub observation_time: DateTime<Utc>,
}

/// Single daily split-adjusted OHLCV bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OhlcvBar {
    pub date: NaiveDate,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub adjusted_close: f64,
    pub volume: u64,
}

/// Validated 1-year split-adjusted daily OHLCV series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OhlcvSeries {
    pub symbol: String,
    pub currency: String,
    pub interval: String,
    pub range: String,
    pub split_adjusted: bool,
    pub observation_time: DateTime<Utc>,
    pub bars: Vec<OhlcvBar>,
}

/// Combined primary and optional secondary quote observations for cross-provider
/// conflict detection (PRD R008 / R009).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketQuoteComparison {
    pub primary: EvidenceEnvelope<MarketQuote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary: Option<EvidenceEnvelope<MarketQuote>>,
}

/// Fail-closed schema parsing errors for market quote and 1y OHLCV wire payloads.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum MarketQuoteParseError {
    #[error("malformed or schema-drifted JSON payload")]
    MalformedJson,

    #[error("duplicate JSON object key rejected")]
    DuplicateJsonKey,

    #[error("schema drift: {reason}")]
    SchemaDrift { reason: &'static str },
}

impl MarketQuoteParseError {
    pub const fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::MalformedJson => "schema_drift_malformed_json",
            Self::DuplicateJsonKey => "schema_drift_duplicate_key",
            Self::SchemaDrift { .. } => "schema_drift_validation_failed",
        }
    }
}

/// Adapter-level errors for configuration, input validation, or authorization revocation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum MarketQuoteError {
    #[error("invalid market quotes adapter configuration: {reason}")]
    InvalidConfig { reason: &'static str },

    #[error("invalid security symbol: {message}")]
    InvalidSymbol { message: String },

    #[error("invalid cache context: {0}")]
    Cache(#[from] CacheError),

    #[error("market quotes request denied because authorization was revoked: {reason:?}")]
    Revoked { reason: RevocationReason },
}

/// Closed-schema wire contract for Market Quote responses (`deny_unknown_fields`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMarketQuotePayload {
    symbol: String,
    currency: String,
    price: f64,
    #[serde(default)]
    previous_close: Option<f64>,
    #[serde(default)]
    day_open: Option<f64>,
    #[serde(default)]
    day_high: Option<f64>,
    #[serde(default)]
    day_low: Option<f64>,
    #[serde(default)]
    volume: Option<u64>,
    observation_time: String,
    #[serde(default)]
    exchange: Option<String>,
    #[serde(default)]
    market_state: Option<String>,
}

/// Closed-schema wire contract for one daily OHLCV bar (`deny_unknown_fields`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOhlcvBar {
    date: String,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    adjusted_close: f64,
    volume: u64,
}

/// Closed-schema wire contract for 1-year split-adjusted OHLCV series (`deny_unknown_fields`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOhlcvSeriesPayload {
    symbol: String,
    currency: String,
    interval: String,
    range: String,
    split_adjusted: bool,
    observation_time: String,
    bars: Vec<RawOhlcvBar>,
}

/// Strictly parses and validates a closed-schema Market Quote JSON payload.
pub fn parse_quote_json(
    raw_json: &str,
    expected_symbol: &str,
    reference_now: DateTime<Utc>,
) -> Result<MarketQuote, MarketQuoteParseError> {
    reject_duplicate_json_keys(raw_json).map_err(|_| MarketQuoteParseError::DuplicateJsonKey)?;
    let raw: RawMarketQuotePayload =
        serde_json::from_str(raw_json).map_err(|_| MarketQuoteParseError::MalformedJson)?;

    let symbol = validate_symbol(&raw.symbol, None, "symbol").map_err(|_| {
        MarketQuoteParseError::SchemaDrift {
            reason: "invalid quote symbol",
        }
    })?;
    let expected = validate_symbol(expected_symbol, None, "expected_symbol").map_err(|_| {
        MarketQuoteParseError::SchemaDrift {
            reason: "invalid expected symbol",
        }
    })?;
    if symbol != expected {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "response symbol does not match requested symbol",
        });
    }

    let currency = validate_iso_currency(&raw.currency)?;
    validate_positive_finite(raw.price, "price must be finite and > 0")?;

    if let Some(prev) = raw.previous_close {
        validate_positive_finite(prev, "previous_close must be finite and > 0")?;
    }
    if let Some(open) = raw.day_open {
        validate_positive_finite(open, "day_open must be finite and > 0")?;
    }
    if let Some(high) = raw.day_high {
        validate_positive_finite(high, "day_high must be finite and > 0")?;
    }
    if let Some(low) = raw.day_low {
        validate_positive_finite(low, "day_low must be finite and > 0")?;
    }
    if let (Some(low), Some(high)) = (raw.day_low, raw.day_high)
        && low > high
    {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "day_low exceeds day_high",
        });
    }
    if let (Some(open), Some(low)) = (raw.day_open, raw.day_low)
        && open < low
    {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "day_open is below day_low",
        });
    }
    if let (Some(open), Some(high)) = (raw.day_open, raw.day_high)
        && open > high
    {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "day_open exceeds day_high",
        });
    }

    let exchange = sanitize_optional_label(raw.exchange, "exchange")?;
    let market_state = sanitize_optional_label(raw.market_state, "market_state")?;
    let observation_time = parse_observation_timestamp(&raw.observation_time, reference_now)?;

    Ok(MarketQuote {
        symbol,
        currency,
        price: raw.price,
        previous_close: raw.previous_close,
        day_open: raw.day_open,
        day_high: raw.day_high,
        day_low: raw.day_low,
        volume: raw.volume,
        exchange,
        market_state,
        observation_time,
    })
}

/// Strictly parses and validates a closed-schema 1-year split-adjusted OHLCV JSON payload.
pub fn parse_ohlcv_1y_json(
    raw_json: &str,
    expected_symbol: &str,
    reference_now: DateTime<Utc>,
) -> Result<OhlcvSeries, MarketQuoteParseError> {
    reject_duplicate_json_keys(raw_json).map_err(|_| MarketQuoteParseError::DuplicateJsonKey)?;
    let raw: RawOhlcvSeriesPayload =
        serde_json::from_str(raw_json).map_err(|_| MarketQuoteParseError::MalformedJson)?;

    let symbol = validate_symbol(&raw.symbol, None, "symbol").map_err(|_| {
        MarketQuoteParseError::SchemaDrift {
            reason: "invalid ohlcv symbol",
        }
    })?;
    let expected = validate_symbol(expected_symbol, None, "expected_symbol").map_err(|_| {
        MarketQuoteParseError::SchemaDrift {
            reason: "invalid expected symbol",
        }
    })?;
    if symbol != expected {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "ohlcv response symbol does not match requested symbol",
        });
    }

    let currency = validate_iso_currency(&raw.currency)?;

    if raw.interval != "1d" {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "ohlcv interval must be \"1d\"",
        });
    }
    if raw.range != "1y" {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "ohlcv range must be \"1y\"",
        });
    }
    if !raw.split_adjusted {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "ohlcv payload must be split_adjusted=true",
        });
    }
    if raw.bars.is_empty() || raw.bars.len() > MAX_OHLCV_1Y_BARS {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "ohlcv bars array must contain 1..=400 daily bars",
        });
    }

    let observation_time = parse_observation_timestamp(&raw.observation_time, reference_now)?;
    let max_allowed_bar_date = reference_now
        .date_naive()
        .succ_opt()
        .unwrap_or_else(|| reference_now.date_naive());
    let max_obs_bar_date = observation_time
        .date_naive()
        .succ_opt()
        .unwrap_or_else(|| observation_time.date_naive());

    let mut bars = Vec::with_capacity(raw.bars.len());
    let mut prev_date: Option<NaiveDate> = None;
    for bar in raw.bars {
        let date = NaiveDate::parse_from_str(bar.date.trim(), "%Y-%m-%d").map_err(|_| {
            MarketQuoteParseError::SchemaDrift {
                reason: "invalid ohlcv bar date (expected YYYY-MM-DD)",
            }
        })?;
        if date > max_allowed_bar_date || date > max_obs_bar_date {
            return Err(MarketQuoteParseError::SchemaDrift {
                reason: "ohlcv bar date exceeds observation or reference date",
            });
        }
        if let Some(prev) = prev_date
            && date <= prev
        {
            return Err(MarketQuoteParseError::SchemaDrift {
                reason: "ohlcv bar dates must be strictly increasing without duplicates",
            });
        }
        validate_positive_finite(bar.open, "ohlcv bar open must be finite and > 0")?;
        validate_positive_finite(bar.high, "ohlcv bar high must be finite and > 0")?;
        validate_positive_finite(bar.low, "ohlcv bar low must be finite and > 0")?;
        validate_positive_finite(bar.close, "ohlcv bar close must be finite and > 0")?;
        validate_positive_finite(
            bar.adjusted_close,
            "ohlcv bar adjusted_close must be finite and > 0",
        )?;
        if bar.low > bar.high
            || bar.open < bar.low
            || bar.open > bar.high
            || bar.close < bar.low
            || bar.close > bar.high
        {
            return Err(MarketQuoteParseError::SchemaDrift {
                reason: "ohlcv bar violates low <= open,close <= high",
            });
        }
        prev_date = Some(date);
        bars.push(OhlcvBar {
            date,
            open: bar.open,
            high: bar.high,
            low: bar.low,
            close: bar.close,
            adjusted_close: bar.adjusted_close,
            volume: bar.volume,
        });
    }

    Ok(OhlcvSeries {
        symbol,
        currency,
        interval: raw.interval,
        range: raw.range,
        split_adjusted: raw.split_adjusted,
        observation_time,
        bars,
    })
}

/// Read-only Market Quote and 1-year split-adjusted OHLCV adapter backed by
/// [`BoundedHttpClient`] and [`AuthPartitionedCache`].
#[derive(Clone)]
pub struct MarketQuotesAdapter {
    http: BoundedHttpClient,
    primary: ValidatedProviderEndpoint,
    secondary: Option<ValidatedProviderEndpoint>,
    quote_cache: AuthPartitionedCache<MarketQuote>,
    ohlcv_cache: AuthPartitionedCache<OhlcvSeries>,
}

impl MarketQuotesAdapter {
    /// Creates a new adapter with default cache capacities attached to `revocation_bus`.
    pub fn new(
        http: BoundedHttpClient,
        primary: MarketQuotesProviderConfig,
        revocation_bus: Arc<RevocationBus>,
    ) -> Result<Self, MarketQuoteError> {
        Self::with_cache_capacity(http, primary, revocation_bus, DEFAULT_MAX_CACHE_ENTRIES)
    }

    /// Creates a new adapter with explicit cache capacity per observation kind.
    pub fn with_cache_capacity(
        http: BoundedHttpClient,
        primary: MarketQuotesProviderConfig,
        revocation_bus: Arc<RevocationBus>,
        max_cache_entries: usize,
    ) -> Result<Self, MarketQuoteError> {
        let primary = primary.validate(http.config().allow_loopback_http)?;
        let quote_cache =
            AuthPartitionedCache::new(Arc::clone(&revocation_bus), max_cache_entries)?;
        let ohlcv_cache = AuthPartitionedCache::new(revocation_bus, max_cache_entries)?;
        Ok(Self {
            http,
            primary,
            secondary: None,
            quote_cache,
            ohlcv_cache,
        })
    }

    /// Configures an optional secondary quote provider for cross-provider
    /// comparison (must have a distinct `provider_id`).
    pub fn with_secondary(
        mut self,
        secondary: MarketQuotesProviderConfig,
    ) -> Result<Self, MarketQuoteError> {
        let validated = secondary.validate(self.http.config().allow_loopback_http)?;
        if validated.provider_id == self.primary.provider_id {
            return Err(MarketQuoteError::InvalidConfig {
                reason: "secondary provider_id must differ from primary provider_id",
            });
        }
        self.secondary = Some(validated);
        Ok(self)
    }

    /// Returns the shared revocation bus attached to this adapter's caches.
    pub fn revocation_bus(&self) -> &Arc<RevocationBus> {
        self.quote_cache.revocation_bus()
    }

    /// Fetches a read-only market quote for `symbol` from the primary provider.
    pub async fn fetch_quote(
        &self,
        ctx: &AdapterRequestContext,
        symbol: &str,
    ) -> Result<EvidenceEnvelope<MarketQuote>, MarketQuoteError> {
        self.fetch_quote_from(&self.primary, ctx, symbol).await
    }

    /// Fetches a market quote from the primary provider and, when configured,
    /// from the secondary provider independently for conflict detection.
    pub async fn fetch_quote_with_secondary(
        &self,
        ctx: &AdapterRequestContext,
        symbol: &str,
    ) -> Result<MarketQuoteComparison, MarketQuoteError> {
        let primary = self.fetch_quote_from(&self.primary, ctx, symbol).await?;
        let secondary = match &self.secondary {
            Some(sec) => Some(self.fetch_quote_from(sec, ctx, symbol).await?),
            None => None,
        };
        Ok(MarketQuoteComparison { primary, secondary })
    }

    /// Fetches a 1-year split-adjusted daily OHLCV series for `symbol`.
    pub async fn fetch_ohlcv_1y(
        &self,
        ctx: &AdapterRequestContext,
        symbol: &str,
    ) -> Result<EvidenceEnvelope<OhlcvSeries>, MarketQuoteError> {
        let normalized_symbol = validate_symbol(symbol, None, "symbol").map_err(|issue| {
            MarketQuoteError::InvalidSymbol {
                message: issue.message,
            }
        })?;
        let canonical_query = canonicalize_sanitized_query(&[
            ("endpoint", "ohlcv"),
            ("interval", "1d"),
            ("range", "1y"),
            ("split_adjusted", "true"),
            ("symbol", normalized_symbol.as_str()),
        ]);
        let cache_key = AdapterCacheKey::new(
            &ctx.principal_id,
            ctx.service_binding_id.clone(),
            ctx.policy_version,
            self.primary.provider_id.clone(),
            canonical_query.clone(),
        )?;

        let stale_fallback = match self.ohlcv_cache.get(&cache_key, ctx.now) {
            CacheLookup::Revoked(reason) => return Err(MarketQuoteError::Revoked { reason }),
            CacheLookup::Fresh(series) => {
                return Ok(build_ohlcv_envelope(
                    &self.primary,
                    canonical_query,
                    series,
                    ctx.now,
                    EvidenceCacheStatus::CacheHit,
                    None,
                    None,
                ));
            }
            CacheLookup::Stale(series) => Some(series),
            CacheLookup::Miss => None,
        };

        let captured_epoch = self
            .ohlcv_cache
            .authorize_fetch(&cache_key)
            .map_err(|reason| MarketQuoteError::Revoked { reason })?;

        let req = apply_provider_auth(
            ReadOnlyRequest::get(&self.primary.ohlcv_url)
                .with_query_param("symbol", &normalized_symbol)
                .with_query_param("interval", "1d")
                .with_query_param("range", "1y")
                .with_query_param("split_adjusted", "true"),
            &self.primary.auth,
        );

        let response = match self.http.execute(&req).await {
            Ok(resp) => resp,
            Err(http_err) => {
                // Re-verify revocation before returning any stale fallback.
                self.ohlcv_cache
                    .revocation_bus()
                    .check_in_flight(&cache_key, captured_epoch)
                    .map_err(|reason| MarketQuoteError::Revoked { reason })?;

                if http_err.is_transient_outage()
                    && let Some(cached_series) = stale_fallback
                {
                    return Ok(build_stale_cache_ohlcv_envelope(
                        &self.primary,
                        canonical_query,
                        cached_series,
                        ctx.now,
                        http_err.diagnostic_code(),
                        http_err.to_string(),
                    ));
                }
                return Ok(build_unavailable_envelope(
                    "ohlcv",
                    &self.primary.provider_id,
                    &self.primary.source_name,
                    &self.primary.ohlcv_locator,
                    canonical_query,
                    ctx.now,
                    EvidenceCacheStatus::LiveFetch,
                    http_err.diagnostic_code(),
                    http_err.to_string(),
                ));
            }
        };

        // Re-check revocation after upstream response before parsing/caching.
        self.ohlcv_cache
            .revocation_bus()
            .check_in_flight(&cache_key, captured_epoch)
            .map_err(|reason| MarketQuoteError::Revoked { reason })?;

        let series = match parse_ohlcv_1y_json(&response.body, &normalized_symbol, ctx.now) {
            Ok(parsed) => parsed,
            Err(parse_err) => {
                return Ok(build_unavailable_envelope(
                    "ohlcv",
                    &self.primary.provider_id,
                    &self.primary.source_name,
                    &self.primary.ohlcv_locator,
                    canonical_query,
                    ctx.now,
                    EvidenceCacheStatus::LiveFetch,
                    parse_err.diagnostic_code(),
                    parse_err.to_string(),
                ));
            }
        };

        if let Err(CacheError::Revoked { reason }) = self.ohlcv_cache.put(
            cache_key,
            series.clone(),
            ctx.now,
            self.primary.ohlcv_cache_ttl,
            self.primary.stale_cache_ttl,
            Some(captured_epoch),
        ) {
            return Err(MarketQuoteError::Revoked { reason });
        }

        Ok(build_ohlcv_envelope(
            &self.primary,
            canonical_query,
            series,
            ctx.now,
            EvidenceCacheStatus::LiveFetch,
            None,
            None,
        ))
    }

    async fn fetch_quote_from(
        &self,
        endpoint: &ValidatedProviderEndpoint,
        ctx: &AdapterRequestContext,
        symbol: &str,
    ) -> Result<EvidenceEnvelope<MarketQuote>, MarketQuoteError> {
        let normalized_symbol = validate_symbol(symbol, None, "symbol").map_err(|issue| {
            MarketQuoteError::InvalidSymbol {
                message: issue.message,
            }
        })?;
        let canonical_query = canonicalize_sanitized_query(&[
            ("endpoint", "quote"),
            ("symbol", normalized_symbol.as_str()),
        ]);
        let cache_key = AdapterCacheKey::new(
            &ctx.principal_id,
            ctx.service_binding_id.clone(),
            ctx.policy_version,
            endpoint.provider_id.clone(),
            canonical_query.clone(),
        )?;

        let stale_fallback = match self.quote_cache.get(&cache_key, ctx.now) {
            CacheLookup::Revoked(reason) => return Err(MarketQuoteError::Revoked { reason }),
            CacheLookup::Fresh(quote) => {
                return Ok(build_quote_envelope(
                    endpoint,
                    canonical_query,
                    quote,
                    ctx.now,
                    EvidenceCacheStatus::CacheHit,
                    None,
                    None,
                ));
            }
            CacheLookup::Stale(quote) => Some(quote),
            CacheLookup::Miss => None,
        };

        let captured_epoch = self
            .quote_cache
            .authorize_fetch(&cache_key)
            .map_err(|reason| MarketQuoteError::Revoked { reason })?;

        let req = apply_provider_auth(
            ReadOnlyRequest::get(&endpoint.quote_url)
                .with_query_param("symbol", &normalized_symbol),
            &endpoint.auth,
        );

        let response = match self.http.execute(&req).await {
            Ok(resp) => resp,
            Err(http_err) => {
                self.quote_cache
                    .revocation_bus()
                    .check_in_flight(&cache_key, captured_epoch)
                    .map_err(|reason| MarketQuoteError::Revoked { reason })?;

                if http_err.is_transient_outage()
                    && let Some(cached_quote) = stale_fallback
                {
                    return Ok(build_stale_cache_quote_envelope(
                        endpoint,
                        canonical_query,
                        cached_quote,
                        ctx.now,
                        http_err.diagnostic_code(),
                        http_err.to_string(),
                    ));
                }
                return Ok(build_unavailable_envelope(
                    "mkt",
                    &endpoint.provider_id,
                    &endpoint.source_name,
                    &endpoint.quote_locator,
                    canonical_query,
                    ctx.now,
                    EvidenceCacheStatus::LiveFetch,
                    http_err.diagnostic_code(),
                    http_err.to_string(),
                ));
            }
        };

        self.quote_cache
            .revocation_bus()
            .check_in_flight(&cache_key, captured_epoch)
            .map_err(|reason| MarketQuoteError::Revoked { reason })?;

        let quote = match parse_quote_json(&response.body, &normalized_symbol, ctx.now) {
            Ok(parsed) => parsed,
            Err(parse_err) => {
                return Ok(build_unavailable_envelope(
                    "mkt",
                    &endpoint.provider_id,
                    &endpoint.source_name,
                    &endpoint.quote_locator,
                    canonical_query,
                    ctx.now,
                    EvidenceCacheStatus::LiveFetch,
                    parse_err.diagnostic_code(),
                    parse_err.to_string(),
                ));
            }
        };

        if let Err(CacheError::Revoked { reason }) = self.quote_cache.put(
            cache_key,
            quote.clone(),
            ctx.now,
            endpoint.quote_cache_ttl,
            endpoint.stale_cache_ttl,
            Some(captured_epoch),
        ) {
            return Err(MarketQuoteError::Revoked { reason });
        }

        Ok(build_quote_envelope(
            endpoint,
            canonical_query,
            quote,
            ctx.now,
            EvidenceCacheStatus::LiveFetch,
            None,
            None,
        ))
    }
}

fn apply_provider_auth(req: ReadOnlyRequest, auth: &ProviderAuth) -> ReadOnlyRequest {
    match auth {
        ProviderAuth::None => req,
        ProviderAuth::Header { name, value } => req.with_sensitive_header(name, value),
        ProviderAuth::QueryParam { name, value } => req.with_sensitive_query_param(name, value),
    }
}

fn build_quote_envelope(
    endpoint: &ValidatedProviderEndpoint,
    query: String,
    quote: MarketQuote,
    retrieved_at: DateTime<Utc>,
    cache_status: EvidenceCacheStatus,
    override_code: Option<String>,
    override_summary: Option<String>,
) -> EvidenceEnvelope<MarketQuote> {
    let obs = quote.observation_time;
    let staleness_secs = age_seconds(retrieved_at, obs);
    let is_stale = staleness_secs > endpoint.quote_freshness_window.as_secs();
    let freshness_status = if is_stale {
        EvidenceFreshnessStatus::Stale
    } else {
        EvidenceFreshnessStatus::Fresh
    };
    let diagnostic_code = override_code.or_else(|| {
        if is_stale {
            Some("quote_observation_stale".to_string())
        } else {
            None
        }
    });
    let diagnostic_summary = override_summary.or_else(|| {
        if is_stale {
            Some(format!(
                "Quote observation age ({staleness_secs}s) exceeds freshness window ({}s).",
                endpoint.quote_freshness_window.as_secs()
            ))
        } else {
            None
        }
    });
    let evidence_id = deterministic_evidence_id(
        "mkt",
        &endpoint.provider_id,
        &query,
        Some(obs),
        retrieved_at,
        freshness_status,
    );
    EvidenceEnvelope {
        evidence_id,
        provider_id: endpoint.provider_id.clone(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: endpoint.source_name.clone(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: endpoint.quote_locator.clone(),
        query,
        observation_time: Some(obs),
        retrieved_at,
        freshness_status,
        cache_status,
        staleness_seconds: Some(staleness_secs),
        diagnostic_code,
        diagnostic_summary,
        payload: Some(quote),
    }
}

fn build_stale_cache_quote_envelope(
    endpoint: &ValidatedProviderEndpoint,
    query: String,
    quote: MarketQuote,
    retrieved_at: DateTime<Utc>,
    upstream_code: &str,
    upstream_summary: String,
) -> EvidenceEnvelope<MarketQuote> {
    let obs = quote.observation_time;
    let staleness_secs = age_seconds(retrieved_at, obs);
    let freshness_status = EvidenceFreshnessStatus::Stale;
    let evidence_id = deterministic_evidence_id(
        "mkt",
        &endpoint.provider_id,
        &query,
        Some(obs),
        retrieved_at,
        freshness_status,
    );
    EvidenceEnvelope {
        evidence_id,
        provider_id: endpoint.provider_id.clone(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: endpoint.source_name.clone(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: endpoint.quote_locator.clone(),
        query,
        observation_time: Some(obs),
        retrieved_at,
        freshness_status,
        cache_status: EvidenceCacheStatus::StaleCache,
        staleness_seconds: Some(staleness_secs),
        diagnostic_code: Some(format!("stale_cache_fallback.{upstream_code}")),
        diagnostic_summary: Some(truncate_diagnostic(&format!(
            "Serving stale cached quote after transient upstream failure: {upstream_summary}"
        ))),
        payload: Some(quote),
    }
}

fn build_ohlcv_envelope(
    endpoint: &ValidatedProviderEndpoint,
    query: String,
    series: OhlcvSeries,
    retrieved_at: DateTime<Utc>,
    cache_status: EvidenceCacheStatus,
    override_code: Option<String>,
    override_summary: Option<String>,
) -> EvidenceEnvelope<OhlcvSeries> {
    let obs = series.observation_time;
    let staleness_secs = age_seconds(retrieved_at, obs);
    let is_stale = staleness_secs > endpoint.ohlcv_freshness_window.as_secs();
    let freshness_status = if is_stale {
        EvidenceFreshnessStatus::Stale
    } else {
        EvidenceFreshnessStatus::Fresh
    };
    let diagnostic_code = override_code.or_else(|| {
        if is_stale {
            Some("ohlcv_observation_stale".to_string())
        } else {
            None
        }
    });
    let diagnostic_summary = override_summary.or_else(|| {
        if is_stale {
            Some(format!(
                "1y OHLCV observation age ({staleness_secs}s) exceeds freshness window ({}s).",
                endpoint.ohlcv_freshness_window.as_secs()
            ))
        } else {
            None
        }
    });
    let evidence_id = deterministic_evidence_id(
        "ohlcv",
        &endpoint.provider_id,
        &query,
        Some(obs),
        retrieved_at,
        freshness_status,
    );
    EvidenceEnvelope {
        evidence_id,
        provider_id: endpoint.provider_id.clone(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: endpoint.source_name.clone(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: endpoint.ohlcv_locator.clone(),
        query,
        observation_time: Some(obs),
        retrieved_at,
        freshness_status,
        cache_status,
        staleness_seconds: Some(staleness_secs),
        diagnostic_code,
        diagnostic_summary,
        payload: Some(series),
    }
}

fn build_stale_cache_ohlcv_envelope(
    endpoint: &ValidatedProviderEndpoint,
    query: String,
    series: OhlcvSeries,
    retrieved_at: DateTime<Utc>,
    upstream_code: &str,
    upstream_summary: String,
) -> EvidenceEnvelope<OhlcvSeries> {
    let obs = series.observation_time;
    let staleness_secs = age_seconds(retrieved_at, obs);
    let freshness_status = EvidenceFreshnessStatus::Stale;
    let evidence_id = deterministic_evidence_id(
        "ohlcv",
        &endpoint.provider_id,
        &query,
        Some(obs),
        retrieved_at,
        freshness_status,
    );
    EvidenceEnvelope {
        evidence_id,
        provider_id: endpoint.provider_id.clone(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: endpoint.source_name.clone(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: endpoint.ohlcv_locator.clone(),
        query,
        observation_time: Some(obs),
        retrieved_at,
        freshness_status,
        cache_status: EvidenceCacheStatus::StaleCache,
        staleness_seconds: Some(staleness_secs),
        diagnostic_code: Some(format!("stale_cache_fallback.{upstream_code}")),
        diagnostic_summary: Some(truncate_diagnostic(&format!(
            "Serving stale cached 1y OHLCV after transient upstream failure: {upstream_summary}"
        ))),
        payload: Some(series),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_unavailable_envelope<T>(
    id_prefix: &str,
    provider_id: &str,
    source_name: &str,
    locator: &str,
    query: String,
    retrieved_at: DateTime<Utc>,
    cache_status: EvidenceCacheStatus,
    diagnostic_code: &str,
    diagnostic_summary: String,
) -> EvidenceEnvelope<T> {
    let freshness_status = EvidenceFreshnessStatus::Unavailable;
    let evidence_id = deterministic_evidence_id(
        id_prefix,
        provider_id,
        &query,
        None,
        retrieved_at,
        freshness_status,
    );
    EvidenceEnvelope {
        evidence_id,
        provider_id: provider_id.to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: source_name.to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: locator.to_string(),
        query,
        observation_time: None,
        retrieved_at,
        freshness_status,
        cache_status,
        staleness_seconds: None,
        diagnostic_code: Some(diagnostic_code.to_string()),
        diagnostic_summary: Some(truncate_diagnostic(&diagnostic_summary)),
        payload: None,
    }
}

fn join_endpoint_url(base_url: &str, path: &str) -> Result<String, MarketQuoteError> {
    let base = base_url.trim().trim_end_matches('/');
    let path = path.trim();
    if base.is_empty()
        || base.contains('?')
        || base.contains('#')
        || !path.starts_with('/')
        || path.contains('?')
        || path.contains('#')
    {
        return Err(MarketQuoteError::InvalidConfig {
            reason: "endpoint base_url must be non-empty without query/fragment and path must start with '/'",
        });
    }
    Ok(format!("{base}{path}"))
}

fn validate_iso_currency(raw: &str) -> Result<String, MarketQuoteParseError> {
    let trimmed = raw.trim();
    if trimmed.len() != 3 || !trimmed.chars().all(|c| c.is_ascii_alphabetic()) {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "currency must be a 3-letter ISO 4217 code",
        });
    }
    let upper = trimmed.to_ascii_uppercase();
    if !VALID_ISO_CURRENCIES.contains(&upper.as_str()) {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "unknown ISO 4217 currency code",
        });
    }
    Ok(upper)
}

fn validate_positive_finite(value: f64, reason: &'static str) -> Result<(), MarketQuoteParseError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(MarketQuoteParseError::SchemaDrift { reason });
    }
    Ok(())
}

fn sanitize_optional_label(
    raw: Option<String>,
    _field: &'static str,
) -> Result<Option<String>, MarketQuoteParseError> {
    match raw {
        None => Ok(None),
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.len() > 64 || trimmed.chars().any(|c| c.is_control()) {
                return Err(MarketQuoteParseError::SchemaDrift {
                    reason: "optional label must be 1..=64 printable characters",
                });
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

fn parse_observation_timestamp(
    raw: &str,
    reference_now: DateTime<Utc>,
) -> Result<DateTime<Utc>, MarketQuoteParseError> {
    let parsed = DateTime::parse_from_rfc3339(raw.trim())
        .map_err(|_| MarketQuoteParseError::SchemaDrift {
            reason: "observation_time must be a valid RFC 3339 timestamp",
        })?
        .with_timezone(&Utc);
    let delta_secs = parsed.signed_duration_since(reference_now).num_seconds();
    if delta_secs > MAX_FUTURE_CLOCK_SKEW_SECS {
        return Err(MarketQuoteParseError::SchemaDrift {
            reason: "observation_time is too far in the future",
        });
    }
    Ok(parsed)
}

fn age_seconds(now: DateTime<Utc>, observation_time: DateTime<Utc>) -> u64 {
    let secs = now.signed_duration_since(observation_time).num_seconds();
    u64::try_from(secs.max(0)).unwrap_or(0)
}

fn truncate_diagnostic(s: &str) -> String {
    s.chars().take(240).collect()
}
