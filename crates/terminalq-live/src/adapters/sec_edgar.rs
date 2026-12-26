//! Independently authored, read-only, closed-schema SEC EDGAR Filings &
//! Earnings/Consensus adapter (PRD R008 / D001 / D007).
//!
//! Guarantees:
//! - Strictly read-only `GET` over [`BoundedHttpClient`] (`rustls`, no redirects,
//!   bounded timeouts/retries, byte caps, credential-free diagnostics).
//! - Auth-partitioned revocation-aware caching via [`AuthPartitionedCache`].
//! - Closed-schema JSON parsing (`#[serde(deny_unknown_fields)]`, duplicate JSON
//!   key rejection, strict `10-K`/`10-Q`/`8-K` form validation, accession number
//!   `^\d{10}-\d{2}-\d{6}$` validation, CIK validation, credential-free section/
//!   page locators, and finite consensus EPS/revenue validation).
//! - Marks consensus estimates older than 30 days (configurable, defaulting to
//!   [`DEFAULT_CONSENSUS_STALENESS_THRESHOLD`]) as `stale` with diagnostic code
//!   `consensus_stale`.
//! - Reports explicit `unavailable` degradation on upstream outage or schema
//!   drift without ever substituting synthetic filings or estimates.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use terminalq_finance::EvidenceSourceKind;
use thiserror::Error;

use crate::adapters::market_quotes::{MAX_CACHE_TTL, MAX_FRESHNESS_WINDOW, ProviderAuth};
use crate::adapters::{
    AdapterRequestContext, CachedFetchError, CachedObservationSpec, EvidenceEnvelope,
    JsonUniqueError, LiveProviderKind, apply_provider_auth, check_unique_json,
    fetch_cached_evidence, join_endpoint_url, parse_rfc3339_bounded, sanitize_bounded_label,
    validate_duration_bound, validate_iso_currency,
};
use crate::cache::{
    AuthPartitionedCache, CacheError, DEFAULT_MAX_CACHE_ENTRIES, RevocationBus, RevocationReason,
    validate_provider_id,
};
use crate::http_client::{
    BoundedHttpClient, ReadOnlyRequest, canonicalize_sanitized_query, is_sensitive_param_name,
    looks_like_secret_value, sanitize_url_locator, validate_request_url,
};
use crate::portfolio_ingest::validate_symbol;

/// Default SEC EDGAR provider identifier matching `contracts/examples/provider-status.json`.
pub const DEFAULT_SEC_EDGAR_PROVIDER_ID: &str = "sec_edgar";

/// Default SEC EDGAR filings metadata endpoint path.
pub const DEFAULT_SEC_FILINGS_PATH: &str = "/v1/sec/filings";

/// Default SEC EDGAR earnings/consensus endpoint path.
pub const DEFAULT_SEC_CONSENSUS_PATH: &str = "/v1/sec/consensus";

/// Default filing metadata freshness window (120 days).
pub const DEFAULT_FILING_FRESHNESS_WINDOW: Duration = Duration::from_secs(120 * 24 * 60 * 60);

/// Default consensus estimate staleness threshold (30 days, per PRD R008 / D007).
pub const DEFAULT_CONSENSUS_STALENESS_THRESHOLD: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Default fresh cache TTL for SEC EDGAR filings (6 hours).
pub const DEFAULT_FILING_CACHE_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// Default fresh cache TTL for consensus estimates (1 hour).
pub const DEFAULT_CONSENSUS_CACHE_TTL: Duration = Duration::from_secs(60 * 60);

/// Hard upper bound on filings returned in one SEC EDGAR response.
pub const MAX_FILINGS_PER_RESPONSE: usize = 100;

/// Hard upper bound on sections attached to a single filing.
pub const MAX_SECTIONS_PER_FILING: usize = 64;

/// Supported SEC filing form types (PRD R008).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SecFormType {
    #[serde(rename = "10-K")]
    Form10K,
    #[serde(rename = "10-Q")]
    Form10Q,
    #[serde(rename = "8-K")]
    Form8K,
}

impl SecFormType {
    /// Canonical SEC form string (`"10-K"`, `"10-Q"`, `"8-K"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Form10K => "10-K",
            Self::Form10Q => "10-Q",
            Self::Form8K => "8-K",
        }
    }

    /// All supported SEC form types in canonical order.
    pub const ALL: [Self; 3] = [Self::Form10K, Self::Form10Q, Self::Form8K];
}

/// Configuration for the read-only SEC EDGAR Filings & Consensus adapter.
#[derive(Debug, Clone)]
pub struct SecEdgarProviderConfig {
    /// Stable lowercase provider identifier (`^[a-z][a-z0-9_.-]{0,63}$`).
    pub provider_id: String,
    /// Safe human-readable source name attached to emitted [`EvidenceEnvelope`] items.
    pub source_name: String,
    /// Base URL without trailing slash (for example `https://data.sec.gov`
    /// or `http://127.0.0.1:<port>` for loopback tests).
    pub base_url: String,
    /// Path appended to `base_url` for filing metadata queries.
    pub filings_path: String,
    /// Path appended to `base_url` for earnings/consensus estimate queries.
    pub consensus_path: String,
    /// Optional brokered authentication material (default [`ProviderAuth::None`]
    /// for public SEC EDGAR endpoints; never read from ambient env vars).
    pub auth: ProviderAuth,
    /// Freshness window beyond which valid filing metadata degrades to `stale`.
    pub filing_freshness_window: Duration,
    /// Freshness window beyond which consensus estimates degrade to `stale`
    /// (defaults to 30 days per PRD R008 / D007).
    pub consensus_freshness_window: Duration,
    /// Fresh cache TTL for filing metadata payloads.
    pub filing_cache_ttl: Duration,
    /// Fresh cache TTL for consensus estimate payloads.
    pub consensus_cache_ttl: Duration,
    /// Optional stale-cache grace window used exclusively as explicit `stale_cache`
    /// fallback on transient upstream outages (never on revocation or schema drift).
    pub stale_cache_ttl: Option<Duration>,
}

impl SecEdgarProviderConfig {
    /// Creates an SEC EDGAR provider configuration with safe defaults.
    pub fn new(source_name: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            provider_id: DEFAULT_SEC_EDGAR_PROVIDER_ID.to_string(),
            source_name: source_name.into(),
            base_url: base_url.into(),
            filings_path: DEFAULT_SEC_FILINGS_PATH.to_string(),
            consensus_path: DEFAULT_SEC_CONSENSUS_PATH.to_string(),
            auth: ProviderAuth::None,
            filing_freshness_window: DEFAULT_FILING_FRESHNESS_WINDOW,
            consensus_freshness_window: DEFAULT_CONSENSUS_STALENESS_THRESHOLD,
            filing_cache_ttl: DEFAULT_FILING_CACHE_TTL,
            consensus_cache_ttl: DEFAULT_CONSENSUS_CACHE_TTL,
            stale_cache_ttl: None,
        }
    }

    fn validate(
        &self,
        allow_loopback_http: bool,
    ) -> Result<ValidatedSecEndpoint, SecEdgarAdapterError> {
        let provider_id = validate_provider_id(self.provider_id.clone()).map_err(|_| {
            SecEdgarAdapterError::InvalidConfig {
                reason: "invalid provider_id",
            }
        })?;
        let source_name = sanitize_bounded_label(
            &self.source_name,
            120,
            "source_name must be 1..=120 non-blank printable characters",
        )
        .map_err(|reason| SecEdgarAdapterError::InvalidConfig { reason })?;

        validate_duration_bound(
            self.filing_freshness_window,
            MAX_FRESHNESS_WINDOW,
            "filing_freshness_window must be positive and <= 365 days",
        )
        .map_err(|reason| SecEdgarAdapterError::InvalidConfig { reason })?;
        validate_duration_bound(
            self.consensus_freshness_window,
            MAX_FRESHNESS_WINDOW,
            "consensus_freshness_window must be positive and <= 365 days",
        )
        .map_err(|reason| SecEdgarAdapterError::InvalidConfig { reason })?;
        validate_duration_bound(
            self.filing_cache_ttl,
            MAX_CACHE_TTL,
            "filing_cache_ttl must be positive and <= 30 days",
        )
        .map_err(|reason| SecEdgarAdapterError::InvalidConfig { reason })?;
        validate_duration_bound(
            self.consensus_cache_ttl,
            MAX_CACHE_TTL,
            "consensus_cache_ttl must be positive and <= 30 days",
        )
        .map_err(|reason| SecEdgarAdapterError::InvalidConfig { reason })?;
        if let Some(st) = self.stale_cache_ttl {
            validate_duration_bound(
                st,
                MAX_CACHE_TTL,
                "stale_cache_ttl when set must be positive and <= 30 days",
            )
            .map_err(|reason| SecEdgarAdapterError::InvalidConfig { reason })?;
        }

        let filings_url = join_endpoint_url(&self.base_url, &self.filings_path)
            .map_err(|reason| SecEdgarAdapterError::InvalidConfig { reason })?;
        let consensus_url = join_endpoint_url(&self.base_url, &self.consensus_path)
            .map_err(|reason| SecEdgarAdapterError::InvalidConfig { reason })?;

        let parsed_filings =
            validate_request_url(&filings_url, allow_loopback_http).map_err(|_| {
                SecEdgarAdapterError::InvalidConfig {
                    reason: "SEC filings endpoint URL violates transport security policy",
                }
            })?;
        let parsed_consensus =
            validate_request_url(&consensus_url, allow_loopback_http).map_err(|_| {
                SecEdgarAdapterError::InvalidConfig {
                    reason: "SEC consensus endpoint URL violates transport security policy",
                }
            })?;

        Ok(ValidatedSecEndpoint {
            provider_id,
            source_name,
            filings_url,
            filings_locator: sanitize_url_locator(&parsed_filings),
            consensus_url,
            consensus_locator: sanitize_url_locator(&parsed_consensus),
            auth: self.auth.clone(),
            filing_freshness_window: self.filing_freshness_window,
            consensus_freshness_window: self.consensus_freshness_window,
            filing_cache_ttl: self.filing_cache_ttl,
            consensus_cache_ttl: self.consensus_cache_ttl,
            stale_cache_ttl: self.stale_cache_ttl,
        })
    }
}

#[derive(Clone)]
struct ValidatedSecEndpoint {
    provider_id: String,
    source_name: String,
    filings_url: String,
    filings_locator: String,
    consensus_url: String,
    consensus_locator: String,
    auth: ProviderAuth,
    filing_freshness_window: Duration,
    consensus_freshness_window: Duration,
    filing_cache_ttl: Duration,
    consensus_cache_ttl: Duration,
    stale_cache_ttl: Option<Duration>,
}

/// Validated section/page locator inside an SEC filing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecFilingSection {
    pub section_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    pub locator: String,
}

/// Validated SEC EDGAR filing metadata (`10-K`, `10-Q`, or `8-K`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecFilingMetadata {
    pub accession_number: String,
    pub form_type: SecFormType,
    pub filing_date: NaiveDate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_date: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_locator: Option<String>,
    pub sections: Vec<SecFilingSection>,
}

/// Validated SEC EDGAR filings response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecFilingsPayload {
    pub symbol: String,
    pub cik: String,
    pub observation_time: DateTime<Utc>,
    pub filings: Vec<SecFilingMetadata>,
}

/// Validated earnings/consensus estimate payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsensusEstimate {
    pub symbol: String,
    pub fiscal_period: String,
    pub currency: String,
    pub eps_estimate: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revenue_estimate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analyst_count: Option<u32>,
    pub estimate_as_of: DateTime<Utc>,
}

/// Fail-closed schema parsing errors for SEC EDGAR filings and consensus payloads.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SecEdgarParseError {
    #[error("malformed or schema-drifted SEC EDGAR JSON payload")]
    MalformedJson,

    #[error("duplicate JSON object key rejected in SEC EDGAR payload")]
    DuplicateJsonKey,

    #[error("SEC EDGAR schema drift: {reason}")]
    SchemaDrift { reason: &'static str },
}

impl SecEdgarParseError {
    pub const fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::MalformedJson => "schema_drift_malformed_json",
            Self::DuplicateJsonKey => "schema_drift_duplicate_key",
            Self::SchemaDrift { .. } => "schema_drift_validation_failed",
        }
    }
}

/// Adapter-level errors for SEC EDGAR configuration, input validation, or revocation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SecEdgarAdapterError {
    #[error("invalid SEC EDGAR adapter configuration: {reason}")]
    InvalidConfig { reason: &'static str },

    #[error("invalid security symbol: {message}")]
    InvalidSymbol { message: String },

    #[error("invalid fiscal period: {reason}")]
    InvalidFiscalPeriod { reason: &'static str },

    #[error("invalid cache context: {0}")]
    Cache(#[from] CacheError),

    #[error("SEC EDGAR request denied because authorization was revoked: {reason:?}")]
    Revoked { reason: RevocationReason },
}

/// Closed-schema wire contract for one filing section (`deny_unknown_fields`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecFilingSection {
    section_id: String,
    title: String,
    #[serde(default)]
    page: Option<u32>,
    locator: String,
}

/// Closed-schema wire contract for one SEC filing (`deny_unknown_fields`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecFilingMetadata {
    accession_number: String,
    form_type: SecFormType,
    filing_date: String,
    #[serde(default)]
    report_date: Option<String>,
    #[serde(default)]
    document_locator: Option<String>,
    #[serde(default)]
    sections: Vec<RawSecFilingSection>,
}

/// Closed-schema wire contract for SEC filings list (`deny_unknown_fields`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecFilingsPayload {
    symbol: String,
    cik: String,
    observation_time: String,
    filings: Vec<RawSecFilingMetadata>,
}

/// Closed-schema wire contract for earnings/consensus estimate (`deny_unknown_fields`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConsensusEstimatePayload {
    symbol: String,
    fiscal_period: String,
    currency: String,
    eps_estimate: f64,
    #[serde(default)]
    revenue_estimate: Option<f64>,
    #[serde(default)]
    analyst_count: Option<u32>,
    estimate_as_of: String,
}

/// Validates a canonical SEC EDGAR accession number (`^\d{10}-\d{2}-\d{6}$`).
pub fn validate_accession_number(raw: &str) -> Result<String, SecEdgarParseError> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 20
        || bytes[10] != b'-'
        || bytes[13] != b'-'
        || !bytes[..10].iter().all(u8::is_ascii_digit)
        || !bytes[11..13].iter().all(u8::is_ascii_digit)
        || !bytes[14..20].iter().all(u8::is_ascii_digit)
    {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "invalid SEC accession number (expected 0000000000-00-000000)",
        });
    }
    Ok(trimmed.to_string())
}

/// Validates and zero-pads a 1..=10-digit SEC CIK to 10 ASCII digits.
pub fn validate_cik(raw: &str) -> Result<String, SecEdgarParseError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 10 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "invalid SEC CIK (expected 1..=10 ASCII digits)",
        });
    }
    if trimmed.bytes().all(|b| b == b'0') {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "SEC CIK must be non-zero",
        });
    }
    Ok(format!("{trimmed:0>10}"))
}

/// Strictly parses and validates a closed-schema SEC EDGAR filings JSON payload.
pub fn parse_sec_filings_json(
    raw_json: &str,
    expected_symbol: &str,
    allowed_forms: &[SecFormType],
    reference_now: DateTime<Utc>,
) -> Result<SecFilingsPayload, SecEdgarParseError> {
    check_unique_json(raw_json).map_err(|err| match err {
        JsonUniqueError::DuplicateKey => SecEdgarParseError::DuplicateJsonKey,
        JsonUniqueError::MalformedJson => SecEdgarParseError::MalformedJson,
    })?;

    let raw: RawSecFilingsPayload =
        serde_json::from_str(raw_json).map_err(|_| SecEdgarParseError::MalformedJson)?;

    let symbol = validate_symbol(&raw.symbol, None, "symbol").map_err(|_| {
        SecEdgarParseError::SchemaDrift {
            reason: "invalid SEC filings symbol",
        }
    })?;
    let expected = validate_symbol(expected_symbol, None, "expected_symbol").map_err(|_| {
        SecEdgarParseError::SchemaDrift {
            reason: "invalid expected symbol",
        }
    })?;
    if symbol != expected {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "SEC filings response symbol does not match requested symbol",
        });
    }

    let cik = validate_cik(&raw.cik)?;
    let observation_time = parse_rfc3339_bounded(
        &raw.observation_time,
        reference_now,
        "SEC filings observation_time must be a valid RFC 3339 timestamp",
        "SEC filings observation_time is too far in the future",
    )
    .map_err(|reason| SecEdgarParseError::SchemaDrift { reason })?;

    if raw.filings.is_empty() || raw.filings.len() > MAX_FILINGS_PER_RESPONSE {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "SEC filings array must contain 1..=100 filings",
        });
    }

    let allowed_set: BTreeSet<SecFormType> = if allowed_forms.is_empty() {
        SecFormType::ALL.into_iter().collect()
    } else {
        allowed_forms.iter().copied().collect()
    };

    let max_allowed_date = reference_now
        .date_naive()
        .succ_opt()
        .unwrap_or_else(|| reference_now.date_naive());

    let mut filings = Vec::with_capacity(raw.filings.len());
    let mut seen_accessions = BTreeSet::new();

    for filing in raw.filings {
        let accession_number = validate_accession_number(&filing.accession_number)?;
        if !seen_accessions.insert(accession_number.clone()) {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "duplicate SEC accession_number in filings payload",
            });
        }
        if !allowed_set.contains(&filing.form_type) {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "SEC filing form_type not in requested forms",
            });
        }

        let filing_date = NaiveDate::parse_from_str(filing.filing_date.trim(), "%Y-%m-%d")
            .map_err(|_| SecEdgarParseError::SchemaDrift {
                reason: "invalid SEC filing_date (expected YYYY-MM-DD)",
            })?;
        if filing_date > max_allowed_date {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "SEC filing_date exceeds reference date",
            });
        }

        let report_date = match filing.report_date {
            None => None,
            Some(rd) => {
                let parsed = NaiveDate::parse_from_str(rd.trim(), "%Y-%m-%d").map_err(|_| {
                    SecEdgarParseError::SchemaDrift {
                        reason: "invalid SEC report_date (expected YYYY-MM-DD)",
                    }
                })?;
                if parsed > filing_date {
                    return Err(SecEdgarParseError::SchemaDrift {
                        reason: "SEC report_date exceeds filing_date",
                    });
                }
                Some(parsed)
            }
        };

        let document_locator = match filing.document_locator {
            None => None,
            Some(loc) => Some(validate_safe_filing_locator(&loc)?),
        };

        if filing.sections.len() > MAX_SECTIONS_PER_FILING {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "SEC filing exceeds maximum 64 sections",
            });
        }

        let mut sections = Vec::with_capacity(filing.sections.len());
        let mut seen_sections = BTreeSet::new();
        for sec in filing.sections {
            let section_id = sanitize_bounded_label(
                &sec.section_id,
                64,
                "section_id must be 1..=64 printable characters",
            )
            .map_err(|reason| SecEdgarParseError::SchemaDrift { reason })?;
            if !seen_sections.insert(section_id.clone()) {
                return Err(SecEdgarParseError::SchemaDrift {
                    reason: "duplicate section_id inside SEC filing",
                });
            }
            let title = sanitize_bounded_label(
                &sec.title,
                160,
                "section title must be 1..=160 printable characters",
            )
            .map_err(|reason| SecEdgarParseError::SchemaDrift { reason })?;
            if sec.page == Some(0) {
                return Err(SecEdgarParseError::SchemaDrift {
                    reason: "section page number must be >= 1 when present",
                });
            }
            let locator = validate_safe_filing_locator(&sec.locator)?;
            sections.push(SecFilingSection {
                section_id,
                title,
                page: sec.page,
                locator,
            });
        }

        filings.push(SecFilingMetadata {
            accession_number,
            form_type: filing.form_type,
            filing_date,
            report_date,
            document_locator,
            sections,
        });
    }

    Ok(SecFilingsPayload {
        symbol,
        cik,
        observation_time,
        filings,
    })
}

/// Strictly parses and validates a closed-schema earnings/consensus estimate JSON payload.
pub fn parse_sec_consensus_json(
    raw_json: &str,
    expected_symbol: &str,
    expected_fiscal_period: Option<&str>,
    reference_now: DateTime<Utc>,
) -> Result<ConsensusEstimate, SecEdgarParseError> {
    check_unique_json(raw_json).map_err(|err| match err {
        JsonUniqueError::DuplicateKey => SecEdgarParseError::DuplicateJsonKey,
        JsonUniqueError::MalformedJson => SecEdgarParseError::MalformedJson,
    })?;

    let raw: RawConsensusEstimatePayload =
        serde_json::from_str(raw_json).map_err(|_| SecEdgarParseError::MalformedJson)?;

    let symbol = validate_symbol(&raw.symbol, None, "symbol").map_err(|_| {
        SecEdgarParseError::SchemaDrift {
            reason: "invalid consensus symbol",
        }
    })?;
    let expected = validate_symbol(expected_symbol, None, "expected_symbol").map_err(|_| {
        SecEdgarParseError::SchemaDrift {
            reason: "invalid expected symbol",
        }
    })?;
    if symbol != expected {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "consensus response symbol does not match requested symbol",
        });
    }

    let fiscal_period = validate_fiscal_period(&raw.fiscal_period).map_err(|_| {
        SecEdgarParseError::SchemaDrift {
            reason: "invalid consensus fiscal_period",
        }
    })?;
    if let Some(expected_fp) = expected_fiscal_period {
        let normalized_expected_fp =
            validate_fiscal_period(expected_fp).map_err(|_| SecEdgarParseError::SchemaDrift {
                reason: "invalid expected fiscal_period",
            })?;
        if fiscal_period != normalized_expected_fp {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "consensus response fiscal_period does not match requested fiscal_period",
            });
        }
    }

    let currency = validate_iso_currency(&raw.currency)
        .map_err(|reason| SecEdgarParseError::SchemaDrift { reason })?;

    if !raw.eps_estimate.is_finite() {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "consensus eps_estimate must be finite",
        });
    }
    if let Some(rev) = raw.revenue_estimate {
        if !rev.is_finite() || rev < 0.0 {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "consensus revenue_estimate must be finite and >= 0",
            });
        }
    }
    if raw.analyst_count == Some(0) {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "consensus analyst_count must be >= 1 when present",
        });
    }

    let estimate_as_of = parse_rfc3339_bounded(
        &raw.estimate_as_of,
        reference_now,
        "consensus estimate_as_of must be a valid RFC 3339 timestamp",
        "consensus estimate_as_of is too far in the future",
    )
    .map_err(|reason| SecEdgarParseError::SchemaDrift { reason })?;

    Ok(ConsensusEstimate {
        symbol,
        fiscal_period,
        currency,
        eps_estimate: raw.eps_estimate,
        revenue_estimate: raw.revenue_estimate,
        analyst_count: raw.analyst_count,
        estimate_as_of,
    })
}

/// Validates a credential-free filing/section locator (either an `https://` URL
/// without userinfo/credentials, or a clean relative archive path starting with `/`).
fn validate_safe_filing_locator(raw: &str) -> Result<String, SecEdgarParseError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(|c| c.is_control()) {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "filing locator must be 1..=512 printable characters",
        });
    }
    if trimmed.starts_with('/') {
        if trimmed.starts_with("//") || trimmed.contains('\\') {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "relative filing locator must be a root-relative path without network-path prefix or backslashes",
            });
        }
        let decoded = percent_decode_strict(trimmed)?;
        if trimmed.contains('?')
            || trimmed.contains('@')
            || decoded.starts_with("//")
            || decoded.contains('\\')
            || decoded.contains('?')
            || decoded.contains('@')
            || component_has_secret(trimmed)
            || component_has_secret(&decoded)
        {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "relative filing locator must not contain query parameters or credentials",
            });
        }
        return Ok(trimmed.to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|_| SecEdgarParseError::SchemaDrift {
        reason: "filing locator must be a valid https URL or '/' relative path",
    })?;
    if parsed.scheme() != "https" {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "absolute filing locator must use https scheme",
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "filing locator must not contain credentials or userinfo",
        });
    }
    if let Some(raw_query) = parsed.query() {
        let decoded_query = percent_decode_strict(raw_query)?;
        if component_has_secret(raw_query) || component_has_secret(&decoded_query) {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "filing locator must not contain credential query parameters",
            });
        }
    }
    for (k, v) in parsed.query_pairs() {
        if is_sensitive_param_name(&k) || looks_like_secret_value(&v) {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "filing locator must not contain credential query parameters",
            });
        }
    }
    let decoded_path = percent_decode_strict(parsed.path())?;
    if decoded_path.contains('\\')
        || decoded_path.contains('@')
        || component_has_secret(parsed.path())
        || component_has_secret(&decoded_path)
    {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "filing locator path must not contain credential tokens",
        });
    }
    if let Some(fragment) = parsed.fragment() {
        let decoded_fragment = percent_decode_strict(fragment)?;
        if component_has_secret(fragment) || component_has_secret(&decoded_fragment) {
            return Err(SecEdgarParseError::SchemaDrift {
                reason: "filing locator fragment must not contain credential tokens",
            });
        }
    }
    Ok(trimmed.to_string())
}

/// Strictly percent-decodes a locator component, rejecting malformed `%`
/// sequences, non-UTF-8 byte sequences, control characters, and nested
/// double-encoding.
fn percent_decode_strict(input: &str) -> Result<String, SecEdgarParseError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(SecEdgarParseError::SchemaDrift {
                    reason: "filing locator contains truncated percent-encoding",
                });
            }
            let hi = hex_nibble(bytes[i + 1]).ok_or(SecEdgarParseError::SchemaDrift {
                reason: "filing locator contains malformed percent-encoding",
            })?;
            let lo = hex_nibble(bytes[i + 2]).ok_or(SecEdgarParseError::SchemaDrift {
                reason: "filing locator contains malformed percent-encoding",
            })?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| SecEdgarParseError::SchemaDrift {
        reason: "filing locator percent-decoding yielded invalid UTF-8",
    })?;
    if decoded.chars().any(|c| c.is_control()) || decoded.contains('%') {
        return Err(SecEdgarParseError::SchemaDrift {
            reason: "filing locator decoded into control characters or nested percent-encoding",
        });
    }
    Ok(decoded)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Checks path, query, or fragment components across standard and alternate
/// parameter delimiters (`/`, `#`, `&`, `;`, `?`, `,`) and all `=`-separated
/// key/value tokens for credential-shaped names or values.
fn component_has_secret(value: &str) -> bool {
    for segment in value.split(['/', '#', '&', ';', '?', ',']) {
        if segment.is_empty() {
            continue;
        }
        if looks_like_secret_value(segment) {
            return true;
        }
        if segment.contains('=') {
            let parts: Vec<&str> = segment.split('=').collect();
            for (idx, part) in parts.iter().enumerate() {
                if looks_like_secret_value(part) {
                    return true;
                }
                if idx + 1 < parts.len() && is_sensitive_param_name(part) {
                    return true;
                }
            }
        }
    }
    false
}

fn validate_fiscal_period(raw: &str) -> Result<String, SecEdgarAdapterError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(SecEdgarAdapterError::InvalidFiscalPeriod {
            reason: "fiscal_period must be 1..=32 ASCII characters",
        });
    }
    let upper = trimmed.to_ascii_uppercase();
    if !upper
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(SecEdgarAdapterError::InvalidFiscalPeriod {
            reason: "fiscal_period must contain only A-Z, 0-9, '-', or '_'",
        });
    }
    Ok(upper)
}

/// Read-only SEC EDGAR Filings & Consensus adapter backed by
/// [`BoundedHttpClient`] and [`AuthPartitionedCache`].
#[derive(Clone)]
pub struct SecEdgarAdapter {
    http: BoundedHttpClient,
    endpoint: ValidatedSecEndpoint,
    filings_cache: AuthPartitionedCache<SecFilingsPayload>,
    consensus_cache: AuthPartitionedCache<ConsensusEstimate>,
}

impl SecEdgarAdapter {
    /// Creates a new SEC EDGAR adapter with default cache capacities attached to `revocation_bus`.
    pub fn new(
        http: BoundedHttpClient,
        config: SecEdgarProviderConfig,
        revocation_bus: Arc<RevocationBus>,
    ) -> Result<Self, SecEdgarAdapterError> {
        Self::with_cache_capacity(http, config, revocation_bus, DEFAULT_MAX_CACHE_ENTRIES)
    }

    /// Creates a new SEC EDGAR adapter with explicit cache capacity per observation kind.
    pub fn with_cache_capacity(
        http: BoundedHttpClient,
        config: SecEdgarProviderConfig,
        revocation_bus: Arc<RevocationBus>,
        max_cache_entries: usize,
    ) -> Result<Self, SecEdgarAdapterError> {
        let endpoint = config.validate(http.config().allow_loopback_http)?;
        let filings_cache =
            AuthPartitionedCache::new(Arc::clone(&revocation_bus), max_cache_entries)?;
        let consensus_cache = AuthPartitionedCache::new(revocation_bus, max_cache_entries)?;
        Ok(Self {
            http,
            endpoint,
            filings_cache,
            consensus_cache,
        })
    }

    /// Returns the shared revocation bus attached to this adapter's caches.
    pub fn revocation_bus(&self) -> &Arc<RevocationBus> {
        self.filings_cache.revocation_bus()
    }

    /// Fetches SEC EDGAR filing metadata (`10-K`, `10-Q`, `8-K`) for `symbol`.
    /// Passing an empty `forms` slice queries all three supported form types.
    pub async fn fetch_filings(
        &self,
        ctx: &AdapterRequestContext,
        symbol: &str,
        forms: &[SecFormType],
    ) -> Result<EvidenceEnvelope<SecFilingsPayload>, SecEdgarAdapterError> {
        let normalized_symbol = normalize_symbol(symbol)?;
        let requested_forms: Vec<SecFormType> = if forms.is_empty() {
            SecFormType::ALL.to_vec()
        } else {
            let unique: BTreeSet<SecFormType> = forms.iter().copied().collect();
            unique.into_iter().collect()
        };
        let forms_param = requested_forms
            .iter()
            .map(|f| f.as_str())
            .collect::<Vec<_>>()
            .join(",");

        let canonical_query = canonicalize_sanitized_query(&[
            ("endpoint", "filings"),
            ("forms", forms_param.as_str()),
            ("symbol", normalized_symbol.as_str()),
        ]);
        let request = apply_provider_auth(
            ReadOnlyRequest::get(&self.endpoint.filings_url)
                .with_query_param("symbol", &normalized_symbol)
                .with_query_param("forms", &forms_param),
            &self.endpoint.auth,
        );
        let spec = CachedObservationSpec {
            id_prefix: "sec",
            provider_id: &self.endpoint.provider_id,
            provider_kind: LiveProviderKind::SecEdgar,
            source_name: &self.endpoint.source_name,
            source_kind: EvidenceSourceKind::Filing,
            locator: &self.endpoint.filings_locator,
            freshness_window: self.endpoint.filing_freshness_window,
            cache_ttl: self.endpoint.filing_cache_ttl,
            stale_cache_ttl: self.endpoint.stale_cache_ttl,
            stale_code: "filing_metadata_stale",
            label: "SEC EDGAR filings",
        };

        fetch_cached_evidence(
            &self.http,
            &self.filings_cache,
            ctx,
            canonical_query,
            request,
            &spec,
            |body| parse_sec_filings_json(body, &normalized_symbol, &requested_forms, ctx.now),
            SecEdgarParseError::diagnostic_code,
            |payload| payload.observation_time,
        )
        .await
        .map_err(|err| match err {
            CachedFetchError::Cache(e) => SecEdgarAdapterError::Cache(e),
            CachedFetchError::Revoked(reason) => SecEdgarAdapterError::Revoked { reason },
        })
    }

    /// Fetches earnings/consensus estimates for `symbol` (optionally scoped to
    /// `fiscal_period`). Marks estimates older than the configured freshness
    /// window (default 30 days) as `stale` (`diagnostic_code: "consensus_stale"`).
    pub async fn fetch_consensus_estimate(
        &self,
        ctx: &AdapterRequestContext,
        symbol: &str,
        fiscal_period: Option<&str>,
    ) -> Result<EvidenceEnvelope<ConsensusEstimate>, SecEdgarAdapterError> {
        let normalized_symbol = normalize_symbol(symbol)?;
        let normalized_period = match fiscal_period {
            Some(fp) => Some(validate_fiscal_period(fp)?),
            None => None,
        };

        let canonical_query = match normalized_period.as_deref() {
            Some(fp) => canonicalize_sanitized_query(&[
                ("endpoint", "consensus"),
                ("fiscal_period", fp),
                ("symbol", normalized_symbol.as_str()),
            ]),
            None => canonicalize_sanitized_query(&[
                ("endpoint", "consensus"),
                ("symbol", normalized_symbol.as_str()),
            ]),
        };

        let mut req = ReadOnlyRequest::get(&self.endpoint.consensus_url)
            .with_query_param("symbol", &normalized_symbol);
        if let Some(fp) = normalized_period.as_deref() {
            req = req.with_query_param("fiscal_period", fp);
        }
        let request = apply_provider_auth(req, &self.endpoint.auth);

        let spec = CachedObservationSpec {
            id_prefix: "sec_est",
            provider_id: &self.endpoint.provider_id,
            provider_kind: LiveProviderKind::SecEdgar,
            source_name: &self.endpoint.source_name,
            source_kind: EvidenceSourceKind::MarketData,
            locator: &self.endpoint.consensus_locator,
            freshness_window: self.endpoint.consensus_freshness_window,
            cache_ttl: self.endpoint.consensus_cache_ttl,
            stale_cache_ttl: self.endpoint.stale_cache_ttl,
            stale_code: "consensus_stale",
            label: "SEC EDGAR consensus estimate",
        };

        fetch_cached_evidence(
            &self.http,
            &self.consensus_cache,
            ctx,
            canonical_query,
            request,
            &spec,
            |body| {
                parse_sec_consensus_json(
                    body,
                    &normalized_symbol,
                    normalized_period.as_deref(),
                    ctx.now,
                )
            },
            SecEdgarParseError::diagnostic_code,
            |estimate| estimate.estimate_as_of,
        )
        .await
        .map_err(|err| match err {
            CachedFetchError::Cache(e) => SecEdgarAdapterError::Cache(e),
            CachedFetchError::Revoked(reason) => SecEdgarAdapterError::Revoked { reason },
        })
    }
}

fn normalize_symbol(symbol: &str) -> Result<String, SecEdgarAdapterError> {
    validate_symbol(symbol, None, "symbol").map_err(|issue| SecEdgarAdapterError::InvalidSymbol {
        message: issue.message,
    })
}
