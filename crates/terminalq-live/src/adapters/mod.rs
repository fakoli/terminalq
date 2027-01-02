//! Independently authored, read-only, closed-schema live financial data adapters
//! and shared [`EvidenceEnvelope`] contracts (PRD R008 / D001).

pub mod bls;
pub mod frankfurter_fx;
pub mod fred;
pub mod macro_extra;
pub mod market_quotes;
pub mod release_calendar;
pub mod rss_atom;
pub mod searxng;
pub mod sec_edgar;
pub mod sec_filings;
pub mod sec_xbrl;
pub mod treasury;

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use terminalq_domain::identity::PrincipalId;
use terminalq_finance::EvidenceSourceKind;

use crate::cache::{
    AdapterCacheKey, AuthPartitionedCache, CacheError, CacheLookup, RevocationReason,
};
use crate::http_client::{BoundedHttpClient, ReadOnlyRequest};
use crate::portfolio_ingest::{IngestError, hex_lower, reject_duplicate_json_keys};

/// Allowed future clock skew for provider observation timestamps (5 minutes).
pub(crate) const MAX_FUTURE_CLOCK_SKEW_SECS: i64 = 300;

/// Supported ISO 4217 3-letter uppercase currency codes.
const VALID_ISO_CURRENCIES: &[&str] = &[
    "AED", "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "ILS",
    "INR", "JPY", "KRW", "MXN", "NOK", "NZD", "PLN", "SAR", "SEK", "SGD", "TRY", "TWD", "USD",
    "ZAR",
];

/// Freshness classification matching `EvidenceFreshnessStatus` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceFreshnessStatus {
    Fresh,
    Stale,
    Unavailable,
}

/// Cache provenance status matching `EvidenceCacheStatus` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceCacheStatus {
    LiveFetch,
    CacheHit,
    StaleCache,
    NotApplicable,
}

/// Live provider category matching `LiveProviderKind` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveProviderKind {
    LocalPortfolio,
    MarketQuotes,
    MacroFred,
    SecEdgar,
    LocalAnvil,
}

/// Transport boundary classification matching `LiveProviderEndpointKind` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveProviderEndpointKind {
    LocalStore,
    LoopbackLocal,
    ExternalReadonly,
}

/// Operational provider readiness matching `LiveProviderStatus` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveProviderStatus {
    Healthy,
    Stale,
    Degraded,
    Unconfigured,
    Unavailable,
}

/// Authorization and clock context passed into every live read-only adapter call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterRequestContext {
    pub principal_id: PrincipalId,
    pub service_binding_id: Option<String>,
    pub policy_version: u64,
    pub now: DateTime<Utc>,
}

impl AdapterRequestContext {
    /// Creates an adapter request context bound to a concrete `ServiceBinding`.
    pub fn for_binding(
        principal_id: PrincipalId,
        service_binding_id: impl Into<String>,
        policy_version: u64,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            principal_id,
            service_binding_id: Some(service_binding_id.into()),
            policy_version,
            now,
        }
    }

    /// Creates an adapter request context without a `ServiceBinding` (for public
    /// unauthenticated read-only endpoints).
    pub fn without_binding(
        principal_id: PrincipalId,
        policy_version: u64,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            principal_id,
            service_binding_id: None,
            policy_version,
            now,
        }
    }
}

/// Structured, credential-free financial evidence envelope emitted by every
/// read-only live adapter (PRD R008).
///
/// - When `freshness_status` is [`EvidenceFreshnessStatus::Fresh`] or
///   [`EvidenceFreshnessStatus::Stale`], `observation_time` and `payload` carry
///   the verified provider observation.
/// - When `freshness_status` is [`EvidenceFreshnessStatus::Unavailable`],
///   `observation_time` and `payload` are strictly `None` (never inventing
///   prices, timestamps, or synthetic fallbacks).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceEnvelope<T> {
    pub evidence_id: String,
    pub provider_id: String,
    pub provider_kind: LiveProviderKind,
    pub source_name: String,
    pub source_kind: EvidenceSourceKind,
    /// Safe credential-free locator (`scheme://host[:port]/path`, zero query/userinfo).
    pub locator: String,
    /// Sanitized canonical query string excluding any credential parameters.
    pub query: String,
    /// Verified provider observation timestamp, or `None` when unavailable.
    pub observation_time: Option<DateTime<Utc>>,
    /// UTC timestamp when the observation (or failed attempt) was retrieved.
    pub retrieved_at: DateTime<Utc>,
    pub freshness_status: EvidenceFreshnessStatus,
    pub cache_status: EvidenceCacheStatus,
    pub staleness_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_summary: Option<String>,
    #[serde(default = "default_none", skip_serializing_if = "Option::is_none")]
    pub payload: Option<T>,
}

fn default_none<T>() -> Option<T> {
    None
}

/// Computes a deterministic contract-compatible `EvidenceItem.evidence_id`
/// matching `^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$`.
pub(crate) fn deterministic_evidence_id(
    prefix: &str,
    provider_id: &str,
    query: &str,
    observation_time: Option<DateTime<Utc>>,
    retrieved_at: DateTime<Utc>,
    freshness: EvidenceFreshnessStatus,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b"|");
    hasher.update(provider_id.as_bytes());
    hasher.update(b"|");
    hasher.update(query.as_bytes());
    hasher.update(b"|");
    if let Some(obs) = observation_time {
        hasher.update(obs.to_rfc3339().as_bytes());
    }
    hasher.update(b"|");
    hasher.update(retrieved_at.to_rfc3339().as_bytes());
    hasher.update(b"|");
    let freshness_tag = match freshness {
        EvidenceFreshnessStatus::Fresh => "fresh",
        EvidenceFreshnessStatus::Stale => "stale",
        EvidenceFreshnessStatus::Unavailable => "unavailable",
    };
    hasher.update(freshness_tag.as_bytes());
    let digest = hex_lower(&hasher.finalize());
    format!("ev_{prefix}_{}", &digest[..16])
}

/// Shared metadata describing how a cached read-only observation builds
/// [`EvidenceEnvelope`] items and enforces freshness/cache policies.
pub(crate) struct CachedObservationSpec<'a> {
    pub id_prefix: &'static str,
    pub provider_id: &'a str,
    pub provider_kind: LiveProviderKind,
    pub source_name: &'a str,
    pub source_kind: EvidenceSourceKind,
    pub locator: &'a str,
    pub freshness_window: Duration,
    pub cache_ttl: Duration,
    pub stale_cache_ttl: Option<Duration>,
    pub stale_code: &'static str,
    pub label: &'static str,
}

/// Internal error returned by [`fetch_cached_evidence`] for cache/revocation failures.
pub(crate) enum CachedFetchError {
    Cache(CacheError),
    Revoked(RevocationReason),
}

/// Shared auth-partitioned cache + [`BoundedHttpClient`] fetch flow used by
/// read-only live adapters so revocation checks, stale-cache fallbacks, and
/// fail-closed unavailable envelopes cannot drift across providers.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn fetch_cached_evidence<T, ParseErr, ParseFn, DiagCodeFn, ObsTimeFn>(
    http: &BoundedHttpClient,
    cache: &AuthPartitionedCache<T>,
    ctx: &AdapterRequestContext,
    canonical_query: String,
    request: ReadOnlyRequest,
    spec: &CachedObservationSpec<'_>,
    parse: ParseFn,
    parse_diag_code: DiagCodeFn,
    observation_time_of: ObsTimeFn,
) -> Result<EvidenceEnvelope<T>, CachedFetchError>
where
    T: Clone + Send + Sync + 'static,
    ParseErr: std::fmt::Display,
    ParseFn: FnOnce(&str) -> Result<T, ParseErr>,
    DiagCodeFn: FnOnce(&ParseErr) -> &'static str,
    ObsTimeFn: Fn(&T) -> DateTime<Utc>,
{
    let cache_key = AdapterCacheKey::new(
        &ctx.principal_id,
        ctx.service_binding_id.clone(),
        ctx.policy_version,
        spec.provider_id.to_string(),
        canonical_query.clone(),
    )
    .map_err(CachedFetchError::Cache)?;

    // Enforce fail-closed durable revocation check BEFORE reading cache or
    // performing any external HTTP call.
    let _pre_epoch = cache
        .revocation_bus()
        .verify_key_durable(&cache_key, ctx.now)
        .await
        .map_err(CachedFetchError::Revoked)?;

    let stale_fallback = match cache.get(&cache_key, ctx.now) {
        CacheLookup::Revoked(reason) => return Err(CachedFetchError::Revoked(reason)),
        CacheLookup::Fresh(value) => {
            let obs = observation_time_of(&value);
            return Ok(build_observation_envelope(
                spec,
                canonical_query,
                value,
                obs,
                ctx.now,
                EvidenceCacheStatus::CacheHit,
                None,
            ));
        }
        CacheLookup::Stale(value) => Some(value),
        CacheLookup::Miss => None,
    };

    let response = match http.execute(&request).await {
        Ok(resp) => resp,
        Err(http_err) => {
            cache
                .revocation_bus()
                .verify_key_durable(&cache_key, ctx.now)
                .await
                .map_err(CachedFetchError::Revoked)?;

            if http_err.is_transient_outage() {
                if let Some(cached) = stale_fallback {
                    let obs = observation_time_of(&cached);
                    return Ok(build_observation_envelope(
                        spec,
                        canonical_query,
                        cached,
                        obs,
                        ctx.now,
                        EvidenceCacheStatus::StaleCache,
                        Some((http_err.diagnostic_code(), http_err.to_string())),
                    ));
                }
            }
            return Ok(build_unavailable_envelope(
                spec,
                canonical_query,
                ctx.now,
                http_err.diagnostic_code(),
                http_err.to_string(),
            ));
        }
    };

    cache
        .revocation_bus()
        .verify_key_durable(&cache_key, ctx.now)
        .await
        .map_err(CachedFetchError::Revoked)?;

    let parsed = match parse(&response.body) {
        Ok(value) => value,
        Err(parse_err) => {
            return Ok(build_unavailable_envelope(
                spec,
                canonical_query,
                ctx.now,
                parse_diag_code(&parse_err),
                parse_err.to_string(),
            ));
        }
    };

    if let Err(err) = cache.put(
        cache_key,
        parsed.clone(),
        ctx.now,
        spec.cache_ttl,
        spec.stale_cache_ttl,
    ) {
        return Err(match err {
            CacheError::Revoked { reason } => CachedFetchError::Revoked(reason),
            other => CachedFetchError::Cache(other),
        });
    }

    let obs = observation_time_of(&parsed);
    Ok(build_observation_envelope(
        spec,
        canonical_query,
        parsed,
        obs,
        ctx.now,
        EvidenceCacheStatus::LiveFetch,
        None,
    ))
}

pub(crate) fn build_observation_envelope<T>(
    spec: &CachedObservationSpec<'_>,
    query: String,
    payload: T,
    observation_time: DateTime<Utc>,
    retrieved_at: DateTime<Utc>,
    cache_status: EvidenceCacheStatus,
    stale_fallback_reason: Option<(&str, String)>,
) -> EvidenceEnvelope<T> {
    let staleness_secs = age_seconds(retrieved_at, observation_time);
    let (freshness_status, diagnostic_code, diagnostic_summary) =
        if let Some((upstream_code, upstream_summary)) = stale_fallback_reason {
            (
                EvidenceFreshnessStatus::Stale,
                Some(format!("stale_cache_fallback.{upstream_code}")),
                Some(truncate_diagnostic(&format!(
                    "Serving stale cached {} after transient upstream failure: {upstream_summary}",
                    spec.label
                ))),
            )
        } else if staleness_secs > spec.freshness_window.as_secs() {
            (
                EvidenceFreshnessStatus::Stale,
                Some(spec.stale_code.to_string()),
                Some(format!(
                    "{} observation age ({staleness_secs}s) exceeds freshness window ({}s).",
                    spec.label,
                    spec.freshness_window.as_secs()
                )),
            )
        } else {
            (EvidenceFreshnessStatus::Fresh, None, None)
        };

    let evidence_id = deterministic_evidence_id(
        spec.id_prefix,
        spec.provider_id,
        &query,
        Some(observation_time),
        retrieved_at,
        freshness_status,
    );
    EvidenceEnvelope {
        evidence_id,
        provider_id: spec.provider_id.to_string(),
        provider_kind: spec.provider_kind,
        source_name: spec.source_name.to_string(),
        source_kind: spec.source_kind,
        locator: spec.locator.to_string(),
        query,
        observation_time: Some(observation_time),
        retrieved_at,
        freshness_status,
        cache_status,
        staleness_seconds: Some(staleness_secs),
        diagnostic_code,
        diagnostic_summary,
        payload: Some(payload),
    }
}

pub(crate) fn build_unavailable_envelope<T>(
    spec: &CachedObservationSpec<'_>,
    query: String,
    retrieved_at: DateTime<Utc>,
    diagnostic_code: &str,
    diagnostic_summary: String,
) -> EvidenceEnvelope<T> {
    let freshness_status = EvidenceFreshnessStatus::Unavailable;
    let evidence_id = deterministic_evidence_id(
        spec.id_prefix,
        spec.provider_id,
        &query,
        None,
        retrieved_at,
        freshness_status,
    );
    EvidenceEnvelope {
        evidence_id,
        provider_id: spec.provider_id.to_string(),
        provider_kind: spec.provider_kind,
        source_name: spec.source_name.to_string(),
        source_kind: spec.source_kind,
        locator: spec.locator.to_string(),
        query,
        observation_time: None,
        retrieved_at,
        freshness_status,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: None,
        diagnostic_code: Some(diagnostic_code.to_string()),
        diagnostic_summary: Some(truncate_diagnostic(&diagnostic_summary)),
        payload: None,
    }
}

pub(crate) enum JsonUniqueError {
    DuplicateKey,
    MalformedJson,
}

pub(crate) fn check_unique_json(raw_json: &str) -> Result<(), JsonUniqueError> {
    reject_duplicate_json_keys(raw_json).map_err(|err| match err {
        IngestError::MalformedJson { message }
            if message.contains("duplicate JSON object key:") =>
        {
            JsonUniqueError::DuplicateKey
        }
        _ => JsonUniqueError::MalformedJson,
    })
}

pub(crate) fn validate_duration_bound(
    value: Duration,
    max_allowed: Duration,
    reason: &'static str,
) -> Result<(), &'static str> {
    if value.is_zero() || value > max_allowed {
        return Err(reason);
    }
    Ok(())
}

pub(crate) fn join_endpoint_url(base_url: &str, path: &str) -> Result<String, &'static str> {
    let base = base_url.trim().trim_end_matches('/');
    let path = path.trim();
    if base.is_empty()
        || base.contains('?')
        || base.contains('#')
        || !path.starts_with('/')
        || path.contains('?')
        || path.contains('#')
    {
        return Err(
            "endpoint base_url must be non-empty without query/fragment and path must start with '/'",
        );
    }
    Ok(format!("{base}{path}"))
}

pub(crate) fn apply_provider_auth(req: ReadOnlyRequest, auth: &ProviderAuth) -> ReadOnlyRequest {
    match auth {
        ProviderAuth::None => req,
        ProviderAuth::Header { name, value } => req.with_sensitive_header(name, value),
        ProviderAuth::QueryParam { name, value } => req.with_sensitive_query_param(name, value),
    }
}

pub(crate) fn parse_rfc3339_bounded(
    raw: &str,
    reference_now: DateTime<Utc>,
    invalid_reason: &'static str,
    future_reason: &'static str,
) -> Result<DateTime<Utc>, &'static str> {
    let parsed = DateTime::parse_from_rfc3339(raw.trim())
        .map_err(|_| invalid_reason)?
        .with_timezone(&Utc);
    let delta_secs = parsed.signed_duration_since(reference_now).num_seconds();
    if delta_secs > MAX_FUTURE_CLOCK_SKEW_SECS {
        return Err(future_reason);
    }
    Ok(parsed)
}

pub(crate) fn validate_iso_currency(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.len() != 3 || !trimmed.chars().all(|c| c.is_ascii_alphabetic()) {
        return Err("currency must be a 3-letter ISO 4217 code");
    }
    let upper = trimmed.to_ascii_uppercase();
    if !VALID_ISO_CURRENCIES.contains(&upper.as_str()) {
        return Err("unknown ISO 4217 currency code");
    }
    Ok(upper)
}

pub(crate) fn sanitize_bounded_label(
    raw: &str,
    max_len: usize,
    reason: &'static str,
) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len || trimmed.chars().any(|c| c.is_control()) {
        return Err(reason);
    }
    Ok(trimmed.to_string())
}

pub(crate) fn age_seconds(now: DateTime<Utc>, observation_time: DateTime<Utc>) -> u64 {
    let secs = now.signed_duration_since(observation_time).num_seconds();
    u64::try_from(secs.max(0)).unwrap_or(0)
}

pub(crate) fn truncate_diagnostic(s: &str) -> String {
    s.chars().take(240).collect()
}

/// Strips inline HTML tags, collapses whitespace, and filters control characters.
pub(crate) fn strip_html_and_collapse(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut in_tag = false;
    let mut last_was_space = true;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !last_was_space {
                    out.push(' ');
                    last_was_space = true;
                }
            }
            _ if in_tag => {}
            c if c.is_whitespace() => {
                if !last_was_space {
                    out.push(' ');
                    last_was_space = true;
                }
            }
            c if !c.is_control() => {
                out.push(c);
                last_was_space = false;
            }
            _ => {}
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.trim().to_owned()
}

/// Validates an external result/feed link strictly via `reqwest::Url::parse`.
pub(crate) fn sanitize_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 {
        return None;
    }
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return None;
    }
    if parsed.host_str().is_none() || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let normalized = parsed.as_str();
    if normalized.len() > 1024 || normalized.chars().any(char::is_control) {
        return None;
    }
    Some(normalized.to_owned())
}

pub use fred::{
    DEFAULT_FRED_CACHE_TTL, DEFAULT_FRED_FRESHNESS_WINDOW, DEFAULT_FRED_OBSERVATIONS_PATH,
    DEFAULT_FRED_PROVIDER_ID, DEFAULT_FRED_SERIES, FredAdapterError, FredMacroAdapter,
    FredObservation, FredParseError, FredProviderConfig, FredSeriesPayload, MAX_FRED_OBSERVATIONS,
    parse_fred_series_json, validate_fred_series_id,
};
pub use market_quotes::{
    DEFAULT_MARKET_QUOTES_PROVIDER_ID, DEFAULT_OHLCV_CACHE_TTL, DEFAULT_OHLCV_FRESHNESS_WINDOW,
    DEFAULT_QUOTE_CACHE_TTL, DEFAULT_QUOTE_FRESHNESS_WINDOW, MarketQuote, MarketQuoteComparison,
    MarketQuoteError, MarketQuoteParseError, MarketQuotesAdapter, MarketQuotesProviderConfig,
    OhlcvBar, OhlcvSeries, ProviderAuth, parse_ohlcv_1y_json, parse_quote_json,
};
pub use sec_edgar::{
    ConsensusEstimate, DEFAULT_CONSENSUS_CACHE_TTL, DEFAULT_CONSENSUS_STALENESS_THRESHOLD,
    DEFAULT_FILING_CACHE_TTL, DEFAULT_FILING_FRESHNESS_WINDOW, DEFAULT_SEC_CONSENSUS_PATH,
    DEFAULT_SEC_EDGAR_PROVIDER_ID, DEFAULT_SEC_FILINGS_PATH, MAX_FILINGS_PER_RESPONSE,
    MAX_SECTIONS_PER_FILING, SecEdgarAdapter, SecEdgarAdapterError, SecEdgarParseError,
    SecEdgarProviderConfig, SecFilingMetadata, SecFilingSection, SecFilingsPayload, SecFormType,
    parse_sec_consensus_json, parse_sec_filings_json, validate_accession_number, validate_cik,
};
pub use sec_filings::{
    ExtractedFilingExcerpt, Form4Owner, Form4Report, Form4Transaction, Form13FHolding,
    Form13FReport, MAX_SEC_HTML_BYTES, MAX_SEC_XML_BYTES, MAX_SECTION_EXCERPT_CHARS, MAX_XML_DEPTH,
    MAX_XML_ELEMENTS, SecFilingsError, SecNarrativeSection, XmlElement, extract_8k_item_202,
    extract_10k_10q_section, extract_exhibit_99_1, parse_13f_info_table_xml, parse_form4_xml,
};
pub use sec_xbrl::{
    BalanceSheet, CashFlowStatement, DEFAULT_MAX_COMPANYFACTS_BYTES, DerivedMarginsAndGrowth,
    IncomeStatement, MAX_NORMALIZED_ANNUAL_PERIODS, MAX_NORMALIZED_QUARTERLY_PERIODS,
    NormalizedCompanyFacts, NormalizedFinancialPeriod, SecXbrlError, XbrlDerivation,
    XbrlFactCitation, XbrlMetricValue, XbrlPeriodKind, normalize_companyfacts_json,
    normalize_companyfacts_json_bounded,
};
