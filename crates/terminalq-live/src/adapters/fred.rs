//! Independently authored, read-only, closed-schema Macro (FRED) adapter
//! (PRD R008 / D001 / D007).
//!
//! Guarantees:
//! - Strictly read-only `GET` over [`BoundedHttpClient`] (`rustls`, no redirects,
//!   bounded timeouts/retries, byte caps, credential-free diagnostics).
//! - Auth-partitioned revocation-aware caching via [`AuthPartitionedCache`].
//! - Retrieves configured macro series (`DGS10`, `DFF`, `DTWEXBGS` by default).
//! - Closed-schema JSON parsing (`#[serde(deny_unknown_fields)]`, duplicate JSON
//!   key rejection, finite numeric validation rejecting `NaN`/`Infinity`,
//!   accepting standard St. Louis Fed FRED envelope metadata fields, skipping
//!   `"."` bank-holiday missing-value observations while failing closed when
//!   zero valid observations remain, strict monotonic observation dates, and
//!   series ID verification).
//! - Stamps verified `observation_time` and `retrieved_at`, flags observations
//!   outside the configured freshness window as `stale`, and strips all
//!   credentials (such as `api_key`) from locators, query metadata, and errors.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use terminalq_finance::EvidenceSourceKind;
use thiserror::Error;

use crate::adapters::market_quotes::{MAX_CACHE_TTL, MAX_FRESHNESS_WINDOW, ProviderAuth};
use crate::adapters::{
    AdapterRequestContext, CachedFetchError, CachedObservationSpec, EvidenceEnvelope,
    JsonUniqueError, LiveProviderKind, MAX_FUTURE_CLOCK_SKEW_SECS, apply_provider_auth,
    check_unique_json, fetch_cached_evidence, join_endpoint_url, parse_rfc3339_bounded,
    sanitize_bounded_label, validate_duration_bound,
};
use crate::cache::{
    AuthPartitionedCache, CacheError, DEFAULT_MAX_CACHE_ENTRIES, RevocationBus, RevocationReason,
    validate_provider_id,
};
use crate::http_client::{
    BoundedHttpClient, ReadOnlyRequest, canonicalize_sanitized_query, sanitize_url_locator,
    validate_request_url,
};

/// Default FRED provider identifier matching `contracts/examples/provider-status.json`.
pub const DEFAULT_FRED_PROVIDER_ID: &str = "fred_macro";

/// Default FRED macro series identifiers required by PRD R008.
pub const DEFAULT_FRED_SERIES: &[&str] = &["DGS10", "DFF", "DTWEXBGS"];

/// Default FRED observations endpoint path.
pub const DEFAULT_FRED_OBSERVATIONS_PATH: &str = "/fred/series/observations";

/// Default macro series freshness window (72 hours, accommodating weekends for daily series).
pub const DEFAULT_FRED_FRESHNESS_WINDOW: Duration = Duration::from_secs(72 * 60 * 60);

/// Default fresh cache TTL for FRED macro series (15 minutes).
pub const DEFAULT_FRED_CACHE_TTL: Duration = Duration::from_secs(15 * 60);

/// Hard upper bound on observations accepted in one FRED series payload.
pub const MAX_FRED_OBSERVATIONS: usize = 500;

/// Configuration for the read-only Macro (FRED) adapter.
#[derive(Debug, Clone)]
pub struct FredProviderConfig {
    /// Stable lowercase provider identifier (`^[a-z][a-z0-9_.-]{0,63}$`).
    pub provider_id: String,
    /// Safe human-readable source name attached to emitted [`EvidenceEnvelope`] items.
    pub source_name: String,
    /// Base URL without trailing slash (for example `https://api.stlouisfed.org`
    /// or `http://127.0.0.1:<port>` for loopback tests).
    pub base_url: String,
    /// Path appended to `base_url` for series observation queries.
    pub observations_path: String,
    /// Configured allowlist of FRED macro series IDs (defaults to `DGS10`, `DFF`, `DTWEXBGS`).
    pub configured_series: Vec<String>,
    /// Brokered authentication material supplied explicitly by the caller
    /// (never read from ambient `*_API_KEY` env vars).
    pub auth: ProviderAuth,
    /// Freshness window beyond which valid macro observations degrade to `stale`.
    pub freshness_window: Duration,
    /// Fresh cache TTL for valid macro series payloads.
    pub cache_ttl: Duration,
    /// Optional stale-cache grace window used exclusively as explicit `stale_cache`
    /// fallback on transient upstream outages (never on revocation or schema drift).
    pub stale_cache_ttl: Option<Duration>,
}

impl FredProviderConfig {
    /// Creates a FRED provider configuration with safe defaults and the three
    /// canonical macro series (`DGS10`, `DFF`, `DTWEXBGS`).
    pub fn new(source_name: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            provider_id: DEFAULT_FRED_PROVIDER_ID.to_string(),
            source_name: source_name.into(),
            base_url: base_url.into(),
            observations_path: DEFAULT_FRED_OBSERVATIONS_PATH.to_string(),
            configured_series: DEFAULT_FRED_SERIES.iter().map(|s| s.to_string()).collect(),
            auth: ProviderAuth::None,
            freshness_window: DEFAULT_FRED_FRESHNESS_WINDOW,
            cache_ttl: DEFAULT_FRED_CACHE_TTL,
            stale_cache_ttl: None,
        }
    }

    fn validate(
        &self,
        allow_loopback_http: bool,
    ) -> Result<ValidatedFredEndpoint, FredAdapterError> {
        let provider_id = validate_provider_id(self.provider_id.clone()).map_err(|_| {
            FredAdapterError::InvalidConfig {
                reason: "invalid provider_id",
            }
        })?;
        let source_name = sanitize_bounded_label(
            &self.source_name,
            120,
            "source_name must be 1..=120 non-blank printable characters",
        )
        .map_err(|reason| FredAdapterError::InvalidConfig { reason })?;

        validate_duration_bound(
            self.freshness_window,
            MAX_FRESHNESS_WINDOW,
            "freshness_window must be positive and <= 365 days",
        )
        .map_err(|reason| FredAdapterError::InvalidConfig { reason })?;
        validate_duration_bound(
            self.cache_ttl,
            MAX_CACHE_TTL,
            "cache_ttl must be positive and <= 30 days",
        )
        .map_err(|reason| FredAdapterError::InvalidConfig { reason })?;
        if let Some(st) = self.stale_cache_ttl {
            validate_duration_bound(
                st,
                MAX_CACHE_TTL,
                "stale_cache_ttl when set must be positive and <= 30 days",
            )
            .map_err(|reason| FredAdapterError::InvalidConfig { reason })?;
        }

        if self.configured_series.is_empty() {
            return Err(FredAdapterError::InvalidConfig {
                reason: "configured_series must contain at least one FRED series ID",
            });
        }
        let mut normalized_series = Vec::with_capacity(self.configured_series.len());
        let mut seen = BTreeSet::new();
        for raw_id in &self.configured_series {
            let normalized =
                validate_fred_series_id(raw_id).map_err(|_| FredAdapterError::InvalidConfig {
                    reason: "configured_series contains an invalid FRED series ID",
                })?;
            if seen.insert(normalized.clone()) {
                normalized_series.push(normalized);
            }
        }

        let observations_url = join_endpoint_url(&self.base_url, &self.observations_path)
            .map_err(|reason| FredAdapterError::InvalidConfig { reason })?;
        let parsed_url =
            validate_request_url(&observations_url, allow_loopback_http).map_err(|_| {
                FredAdapterError::InvalidConfig {
                    reason: "FRED observations endpoint URL violates transport security policy",
                }
            })?;

        Ok(ValidatedFredEndpoint {
            provider_id,
            source_name,
            observations_url,
            observations_locator: sanitize_url_locator(&parsed_url),
            configured_series: normalized_series,
            configured_set: seen,
            auth: self.auth.clone(),
            freshness_window: self.freshness_window,
            cache_ttl: self.cache_ttl,
            stale_cache_ttl: self.stale_cache_ttl,
        })
    }
}

#[derive(Clone)]
struct ValidatedFredEndpoint {
    provider_id: String,
    source_name: String,
    observations_url: String,
    observations_locator: String,
    configured_series: Vec<String>,
    configured_set: BTreeSet<String>,
    auth: ProviderAuth,
    freshness_window: Duration,
    cache_ttl: Duration,
    stale_cache_ttl: Option<Duration>,
}

/// Single validated FRED macro observation point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FredObservation {
    pub date: NaiveDate,
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realtime_start: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realtime_end: Option<NaiveDate>,
}

/// Validated FRED macro series payload emitted inside [`EvidenceEnvelope`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FredSeriesPayload {
    pub series_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency: Option<String>,
    pub observation_time: DateTime<Utc>,
    pub latest_value: f64,
    pub observations: Vec<FredObservation>,
    /// Number of `"value": "."` bank-holiday / missing-observation rows skipped
    /// while preserving all valid finite numeric observations.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub omitted_missing_observations: u64,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// Fail-closed schema parsing errors for FRED observation wire payloads.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum FredParseError {
    #[error("malformed or schema-drifted FRED JSON payload")]
    MalformedJson,

    #[error("duplicate JSON object key rejected in FRED payload")]
    DuplicateJsonKey,

    #[error("FRED schema drift: {reason}")]
    SchemaDrift { reason: &'static str },
}

impl FredParseError {
    pub const fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::MalformedJson => "schema_drift_malformed_json",
            Self::DuplicateJsonKey => "schema_drift_duplicate_key",
            Self::SchemaDrift { .. } => "schema_drift_validation_failed",
        }
    }
}

/// Adapter-level errors for FRED configuration, series selection, or revocation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum FredAdapterError {
    #[error("invalid FRED adapter configuration: {reason}")]
    InvalidConfig { reason: &'static str },

    #[error("invalid FRED series ID: {reason}")]
    InvalidSeriesId { reason: &'static str },

    #[error("FRED series '{series_id}' is not in configured_series")]
    UnconfiguredSeries { series_id: String },

    #[error("invalid cache context: {0}")]
    Cache(#[from] CacheError),

    #[error("FRED request denied because authorization was revoked: {reason:?}")]
    Revoked { reason: RevocationReason },
}

/// Wire representation of a FRED observation value: either a JSON number or a
/// decimal string (matching FRED's `observations[].value` string representation).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawFredValue {
    Number(f64),
    Text(String),
}

/// Closed-schema wire contract for one FRED observation (`deny_unknown_fields`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFredObservation {
    date: String,
    value: RawFredValue,
    #[serde(default)]
    realtime_start: Option<String>,
    #[serde(default)]
    realtime_end: Option<String>,
}

/// Closed-schema wire contract for a FRED series observation response (`deny_unknown_fields`).
///
/// Accepts both the verbatim St. Louis Fed `/fred/series/observations` JSON
/// envelope (where `series_id` is omitted and standard metadata fields such as
/// `realtime_start`, `realtime_end`, `observation_start`, `observation_end`,
/// `output_type`, `file_type`, `order_by`, `sort_order`, `count`, `offset`,
/// `limit` are present) and explicit-`series_id` test fixtures.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFredPayload {
    #[serde(default)]
    series_id: Option<String>,
    #[serde(default)]
    realtime_start: Option<String>,
    #[serde(default)]
    realtime_end: Option<String>,
    #[serde(default)]
    observation_start: Option<String>,
    #[serde(default)]
    observation_end: Option<String>,
    #[serde(default)]
    units: Option<String>,
    #[serde(default)]
    output_type: Option<u64>,
    #[serde(default)]
    file_type: Option<String>,
    #[serde(default)]
    order_by: Option<String>,
    #[serde(default)]
    sort_order: Option<String>,
    #[serde(default)]
    count: Option<u64>,
    #[serde(default)]
    offset: Option<u64>,
    #[serde(default)]
    limit: Option<u64>,
    #[serde(default)]
    frequency: Option<String>,
    #[serde(default)]
    observation_time: Option<String>,
    observations: Vec<RawFredObservation>,
}

/// Validates and normalizes a FRED series identifier (`^[A-Z][A-Z0-9_]{0,31}$`).
pub fn validate_fred_series_id(raw: &str) -> Result<String, FredAdapterError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(FredAdapterError::InvalidSeriesId {
            reason: "FRED series ID must be 1..=32 ASCII characters",
        });
    }
    let upper = trimmed.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    if !bytes[0].is_ascii_uppercase()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(FredAdapterError::InvalidSeriesId {
            reason: "FRED series ID must start with A-Z and contain only A-Z, 0-9, or '_'",
        });
    }
    Ok(upper)
}

/// Strictly parses and validates a closed-schema FRED series JSON payload.
pub fn parse_fred_series_json(
    raw_json: &str,
    expected_series_id: &str,
    reference_now: DateTime<Utc>,
) -> Result<FredSeriesPayload, FredParseError> {
    check_unique_json(raw_json).map_err(|err| match err {
        JsonUniqueError::DuplicateKey => FredParseError::DuplicateJsonKey,
        JsonUniqueError::MalformedJson => FredParseError::MalformedJson,
    })?;

    let raw: RawFredPayload =
        serde_json::from_str(raw_json).map_err(|_| FredParseError::MalformedJson)?;

    let expected =
        validate_fred_series_id(expected_series_id).map_err(|_| FredParseError::SchemaDrift {
            reason: "invalid expected FRED series_id",
        })?;
    let series_id = match raw.series_id {
        Some(raw_id) => {
            let parsed_id =
                validate_fred_series_id(&raw_id).map_err(|_| FredParseError::SchemaDrift {
                    reason: "invalid FRED series_id in response",
                })?;
            if parsed_id != expected {
                return Err(FredParseError::SchemaDrift {
                    reason: "FRED response series_id does not match requested series_id",
                });
            }
            parsed_id
        }
        None => expected,
    };

    validate_optional_date_pair(
        raw.realtime_start.as_deref(),
        raw.realtime_end.as_deref(),
        "invalid FRED envelope realtime_start date (expected YYYY-MM-DD)",
        "invalid FRED envelope realtime_end date (expected YYYY-MM-DD)",
        "FRED envelope realtime_start exceeds realtime_end",
    )?;
    validate_optional_date_pair(
        raw.observation_start.as_deref(),
        raw.observation_end.as_deref(),
        "invalid FRED envelope observation_start date (expected YYYY-MM-DD)",
        "invalid FRED envelope observation_end date (expected YYYY-MM-DD)",
        "FRED envelope observation_start exceeds observation_end",
    )?;
    if let Some(output_type) = raw.output_type {
        if !(1..=4).contains(&output_type) {
            return Err(FredParseError::SchemaDrift {
                reason: "FRED output_type must be in 1..=4",
            });
        }
    }
    if let Some(file_type) = raw.file_type.as_deref() {
        if !file_type.trim().eq_ignore_ascii_case("json") {
            return Err(FredParseError::SchemaDrift {
                reason: "FRED file_type must be json",
            });
        }
    }
    if let Some(order_by) = raw.order_by.as_deref() {
        sanitize_bounded_label(order_by, 64, "order_by must be 1..=64 printable characters")
            .map_err(|reason| FredParseError::SchemaDrift { reason })?;
    }
    let descending = match raw.sort_order.as_deref() {
        None => false,
        Some(order) if order.trim().eq_ignore_ascii_case("asc") => false,
        Some(order) if order.trim().eq_ignore_ascii_case("desc") => true,
        Some(_) => {
            return Err(FredParseError::SchemaDrift {
                reason: "FRED sort_order must be 'asc' or 'desc'",
            });
        }
    };
    let _ = (raw.count, raw.offset, raw.limit);

    let units = match raw.units {
        None => None,
        Some(u) => Some(
            sanitize_bounded_label(&u, 64, "units must be 1..=64 printable characters")
                .map_err(|reason| FredParseError::SchemaDrift { reason })?,
        ),
    };
    let frequency = match raw.frequency {
        None => None,
        Some(f) => Some(
            sanitize_bounded_label(&f, 32, "frequency must be 1..=32 printable characters")
                .map_err(|reason| FredParseError::SchemaDrift { reason })?,
        ),
    };

    if raw.observations.is_empty() || raw.observations.len() > MAX_FRED_OBSERVATIONS {
        return Err(FredParseError::SchemaDrift {
            reason: "FRED observations array must contain 1..=500 items",
        });
    }

    let max_allowed_date = reference_now
        .date_naive()
        .succ_opt()
        .unwrap_or_else(|| reference_now.date_naive());

    let mut observations = Vec::with_capacity(raw.observations.len());
    let mut prev_date: Option<NaiveDate> = None;
    let mut omitted_missing_observations: u64 = 0;

    for obs in raw.observations {
        let date = parse_fred_date(
            &obs.date,
            "invalid FRED observation date (expected YYYY-MM-DD)",
        )?;
        if date > max_allowed_date {
            return Err(FredParseError::SchemaDrift {
                reason: "FRED observation date exceeds reference date",
            });
        }
        if let Some(prev) = prev_date {
            let ordering_ok = if descending { date < prev } else { date > prev };
            if !ordering_ok {
                return Err(FredParseError::SchemaDrift {
                    reason: "FRED observation dates must be strictly monotonic without duplicates",
                });
            }
        }

        let realtime_start = match obs.realtime_start {
            None => None,
            Some(s) => Some(parse_fred_date(
                &s,
                "invalid FRED realtime_start date (expected YYYY-MM-DD)",
            )?),
        };
        let realtime_end = match obs.realtime_end {
            None => None,
            Some(s) => Some(parse_fred_date(
                &s,
                "invalid FRED realtime_end date (expected YYYY-MM-DD)",
            )?),
        };
        if let (Some(rs), Some(re)) = (realtime_start, realtime_end) {
            if rs > re {
                return Err(FredParseError::SchemaDrift {
                    reason: "FRED realtime_start exceeds realtime_end",
                });
            }
        }

        prev_date = Some(date);
        match parse_finite_fred_value(obs.value)? {
            Some(value) => {
                observations.push(FredObservation {
                    date,
                    value,
                    realtime_start,
                    realtime_end,
                });
            }
            None => {
                omitted_missing_observations = omitted_missing_observations.saturating_add(1);
            }
        }
    }

    if descending {
        observations.reverse();
    }

    let Some(last) = observations.last() else {
        return Err(FredParseError::SchemaDrift {
            reason: "FRED observations contain no valid finite numeric values",
        });
    };
    let latest_value = last.value;
    let observation_time = match raw.observation_time {
        Some(ts) => {
            let parsed = parse_rfc3339_bounded(
                &ts,
                reference_now,
                "FRED observation_time must be a valid RFC 3339 timestamp",
                "FRED observation_time is too far in the future",
            )
            .map_err(|reason| FredParseError::SchemaDrift { reason })?;
            let obs_date = parsed.date_naive();
            let max_aligned_date = last.date.succ_opt().unwrap_or(last.date);
            if obs_date < last.date || obs_date > max_aligned_date {
                return Err(FredParseError::SchemaDrift {
                    reason: "FRED observation_time does not match latest observation date",
                });
            }
            parsed
        }
        None => {
            let derived = last
                .date
                .and_hms_opt(0, 0, 0)
                .expect("midnight is always valid")
                .and_utc();
            if derived.signed_duration_since(reference_now).num_seconds()
                > MAX_FUTURE_CLOCK_SKEW_SECS
            {
                return Err(FredParseError::SchemaDrift {
                    reason: "FRED derived observation_time is too far in the future",
                });
            }
            derived
        }
    };

    Ok(FredSeriesPayload {
        series_id,
        units,
        frequency,
        observation_time,
        latest_value,
        observations,
        omitted_missing_observations,
    })
}

fn validate_optional_date_pair(
    start: Option<&str>,
    end: Option<&str>,
    start_reason: &'static str,
    end_reason: &'static str,
    order_reason: &'static str,
) -> Result<(), FredParseError> {
    let parsed_start = match start {
        None => None,
        Some(raw) => Some(parse_fred_date(raw, start_reason)?),
    };
    let parsed_end = match end {
        None => None,
        Some(raw) => Some(parse_fred_date(raw, end_reason)?),
    };
    if let (Some(s), Some(e)) = (parsed_start, parsed_end) {
        if s > e {
            return Err(FredParseError::SchemaDrift {
                reason: order_reason,
            });
        }
    }
    Ok(())
}

fn parse_fred_date(raw: &str, reason: &'static str) -> Result<NaiveDate, FredParseError> {
    NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        .map_err(|_| FredParseError::SchemaDrift { reason })
}

/// Parses a FRED observation value, returning `Ok(None)` for FRED's standard
/// `"."` missing-observation / bank-holiday sentinel and failing closed on
/// empty strings, non-numeric text, or non-finite numbers (`NaN`/`Infinity`).
fn parse_finite_fred_value(raw: RawFredValue) -> Result<Option<f64>, FredParseError> {
    let val = match raw {
        RawFredValue::Number(n) => n,
        RawFredValue::Text(s) => {
            let trimmed = s.trim();
            if trimmed == "." {
                return Ok(None);
            }
            if trimmed.is_empty() {
                return Err(FredParseError::SchemaDrift {
                    reason: "FRED observation value is empty",
                });
            }
            trimmed
                .parse::<f64>()
                .map_err(|_| FredParseError::SchemaDrift {
                    reason: "FRED observation value is not a valid finite number",
                })?
        }
    };
    if !val.is_finite() {
        return Err(FredParseError::SchemaDrift {
            reason: "FRED observation value must be finite (NaN/Infinity rejected)",
        });
    }
    Ok(Some(val))
}

/// Read-only Macro (FRED) adapter backed by [`BoundedHttpClient`] and
/// [`AuthPartitionedCache`].
#[derive(Clone)]
pub struct FredMacroAdapter {
    http: BoundedHttpClient,
    endpoint: ValidatedFredEndpoint,
    cache: AuthPartitionedCache<FredSeriesPayload>,
}

impl FredMacroAdapter {
    /// Creates a new FRED adapter with default cache capacity attached to `revocation_bus`.
    pub fn new(
        http: BoundedHttpClient,
        config: FredProviderConfig,
        revocation_bus: Arc<RevocationBus>,
    ) -> Result<Self, FredAdapterError> {
        Self::with_cache_capacity(http, config, revocation_bus, DEFAULT_MAX_CACHE_ENTRIES)
    }

    /// Creates a new FRED adapter with explicit cache capacity.
    pub fn with_cache_capacity(
        http: BoundedHttpClient,
        config: FredProviderConfig,
        revocation_bus: Arc<RevocationBus>,
        max_cache_entries: usize,
    ) -> Result<Self, FredAdapterError> {
        let endpoint = config.validate(http.config().allow_loopback_http)?;
        let cache = AuthPartitionedCache::new(revocation_bus, max_cache_entries)?;
        Ok(Self {
            http,
            endpoint,
            cache,
        })
    }

    /// Returns the configured macro series IDs in deterministic order.
    pub fn configured_series(&self) -> &[String] {
        &self.endpoint.configured_series
    }

    /// Returns the shared revocation bus attached to this adapter's cache.
    pub fn revocation_bus(&self) -> &Arc<RevocationBus> {
        self.cache.revocation_bus()
    }

    /// Fetches a single configured FRED macro series (`DGS10`, `DFF`, `DTWEXBGS`, etc.).
    pub async fn fetch_series(
        &self,
        ctx: &AdapterRequestContext,
        series_id: &str,
    ) -> Result<EvidenceEnvelope<FredSeriesPayload>, FredAdapterError> {
        let normalized_id = validate_fred_series_id(series_id)?;
        if !self.endpoint.configured_set.contains(&normalized_id) {
            return Err(FredAdapterError::UnconfiguredSeries {
                series_id: normalized_id,
            });
        }

        let canonical_query = canonicalize_sanitized_query(&[
            ("file_type", "json"),
            ("series_id", normalized_id.as_str()),
        ]);
        let request = apply_provider_auth(
            ReadOnlyRequest::get(&self.endpoint.observations_url)
                .with_query_param("series_id", &normalized_id)
                .with_query_param("file_type", "json"),
            &self.endpoint.auth,
        );
        let spec = CachedObservationSpec {
            id_prefix: "fred",
            provider_id: &self.endpoint.provider_id,
            provider_kind: LiveProviderKind::MacroFred,
            source_name: &self.endpoint.source_name,
            source_kind: EvidenceSourceKind::MarketData,
            locator: &self.endpoint.observations_locator,
            freshness_window: self.endpoint.freshness_window,
            cache_ttl: self.endpoint.cache_ttl,
            stale_cache_ttl: self.endpoint.stale_cache_ttl,
            stale_code: "macro_observation_stale",
            label: "FRED macro series",
        };

        fetch_cached_evidence(
            &self.http,
            &self.cache,
            ctx,
            canonical_query,
            request,
            &spec,
            |body| parse_fred_series_json(body, &normalized_id, ctx.now),
            FredParseError::diagnostic_code,
            |payload| payload.observation_time,
        )
        .await
        .map_err(|err| match err {
            CachedFetchError::Cache(e) => FredAdapterError::Cache(e),
            CachedFetchError::Revoked(reason) => FredAdapterError::Revoked { reason },
        })
    }

    /// Fetches all configured macro series (`DGS10`, `DFF`, `DTWEXBGS` by default)
    /// in deterministic configured order.
    pub async fn fetch_configured_series(
        &self,
        ctx: &AdapterRequestContext,
    ) -> Result<Vec<EvidenceEnvelope<FredSeriesPayload>>, FredAdapterError> {
        let mut results = Vec::with_capacity(self.endpoint.configured_series.len());
        for series_id in &self.endpoint.configured_series {
            results.push(self.fetch_series(ctx, series_id).await?);
        }
        Ok(results)
    }
}
