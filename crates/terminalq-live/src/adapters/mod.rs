//! Independently authored, read-only, closed-schema live financial data adapters
//! and shared [`EvidenceEnvelope`] contracts (PRD R008 / D001).

pub mod market_quotes;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use terminalq_domain::identity::PrincipalId;
use terminalq_finance::EvidenceSourceKind;

use crate::portfolio_ingest::hex_lower;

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

pub use market_quotes::{
    DEFAULT_MARKET_QUOTES_PROVIDER_ID, DEFAULT_OHLCV_CACHE_TTL, DEFAULT_OHLCV_FRESHNESS_WINDOW,
    DEFAULT_QUOTE_CACHE_TTL, DEFAULT_QUOTE_FRESHNESS_WINDOW, MarketQuote, MarketQuoteComparison,
    MarketQuoteError, MarketQuoteParseError, MarketQuotesAdapter, MarketQuotesProviderConfig,
    OhlcvBar, OhlcvSeries, ProviderAuth, parse_ohlcv_1y_json, parse_quote_json,
};
