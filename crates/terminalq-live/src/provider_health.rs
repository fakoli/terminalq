//! Credential-free live provider health and readiness evaluator (PRD R009 / D009).
//!
//! Synthesizes closed-schema [`ProviderHealthSummary`] entries shared by
//! `Health.live_providers` and `GET /api/v1/live/providers/status`
//! ([`LiveProvidersStatus`]) while enforcing every OpenAPI conditional invariant:
//! - Strictly `read_only: true`, `synthetic_fallback_allowed: false`, and
//!   `paid_api_disabled: true`.
//! - Zero credentials, raw provider bodies, personal paths, or private holdings
//!   in any serialized field.
//! - Exact status-to-freshness coupling (`unconfigured`, `healthy`, `stale`,
//!   `degraded`, `unavailable`).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::adapters::{
    EvidenceCacheStatus, EvidenceEnvelope, EvidenceFreshnessStatus, LiveProviderEndpointKind,
    LiveProviderKind, LiveProviderStatus, age_seconds,
};
use crate::cache::validate_provider_id;
use crate::conflict_ledger::{format_utc_z, is_valid_contract_identifier};
use crate::http_client::{is_sensitive_param_name, looks_like_secret_value};
use crate::optional_provider::LicenseClass;
use crate::portfolio_store::validate_vault_ref;
use crate::rate_limit::CircuitState;

/// Credential-free disk usage and entry counts for the local two-tier archival cache
/// matching `components.schemas.ArchivalCacheTelemetry` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivalCacheTelemetry {
    pub used_bytes: u64,
    pub cap_bytes: u64,
    pub immutable_entry_count: u64,
    pub volatile_entry_count: u64,
}

/// Per-host pacing, retry, and circuit-breaker telemetry snapshot
/// matching `components.schemas.ProviderHostTelemetry` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderHostTelemetry {
    pub host: String,
    pub domain_family: String,
    pub effective_rps: u64,
    pub circuit_state: CircuitState,
    pub delayed_requests: u64,
    pub throttled_429_count: u64,
    pub server_error_count: u64,
}

/// Maximum UTF-8 character length of `ProviderHealthSummary.diagnostic_summary`
/// and `LiveProvidersStatus.remediation` entries (`contracts/openapi.yaml`).
pub const MAX_DIAGNOSTIC_SUMMARY_LEN: usize = 240;

/// Maximum length of `ProviderHealthSummary.diagnostic_code` (`contracts/openapi.yaml`).
pub const MAX_DIAGNOSTIC_CODE_LEN: usize = 64;

/// Active operating mode matching `LiveProvidersStatus.mode` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveOperatingMode {
    Synthetic,
    Live,
}

/// Aggregate readiness across live providers matching `LiveProvidersStatus.overall_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveOverallStatus {
    Ok,
    Degraded,
    Unconfigured,
}

/// Closed-schema credential-free readiness summary for one live read-only provider
/// matching `components.schemas.ProviderHealthSummary` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderHealthSummary {
    pub provider_id: String,
    pub provider_kind: LiveProviderKind,
    pub display_name: String,
    pub status: LiveProviderStatus,
    pub freshness_status: EvidenceFreshnessStatus,
    pub cache_status: EvidenceCacheStatus,
    pub read_only: bool,
    pub configured: bool,
    pub provider_binding_id: Option<String>,
    pub vault_ref: Option<String>,
    pub endpoint_kind: LiveProviderEndpointKind,
    pub last_observation_at: Option<String>,
    pub last_success_at: Option<String>,
    pub checked_at: String,
    pub staleness_seconds: Option<u64>,
    pub conflict_count: u32,
    pub diagnostic_code: Option<String>,
    pub diagnostic_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_class: Option<LicenseClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redistribution_allowed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_breaker_state: Option<CircuitState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_rpm: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_quota_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_quota_limit: Option<u64>,
}

impl ProviderHealthSummary {
    /// Verifies every `contracts/openapi.yaml` `ProviderHealthSummary` field
    /// format and `allOf` conditional invariant.
    pub fn invariants_hold(&self) -> bool {
        if validate_provider_id(self.provider_id.clone()).is_err()
            || !self.read_only
            || self.display_name.trim().is_empty()
            || self.display_name.chars().count() > 120
            || self.checked_at.trim().is_empty()
        {
            return false;
        }
        if let Some(binding_id) = &self.provider_binding_id {
            if !is_valid_contract_identifier(binding_id) {
                return false;
            }
        }
        if let Some(vref) = &self.vault_ref {
            if validate_vault_ref(vref).is_err() {
                return false;
            }
        }
        if let Some(code) = &self.diagnostic_code {
            if !is_valid_diagnostic_code(code) {
                return false;
            }
        }
        if let Some(summary) = &self.diagnostic_summary {
            if summary.trim().is_empty()
                || summary.chars().count() > MAX_DIAGNOSTIC_SUMMARY_LEN
                || contains_forbidden_diagnostic_content(summary, &[])
            {
                return false;
            }
        }
        if let Some(text) = &self.attribution_text {
            if text.trim().is_empty()
                || text.chars().count() > 320
                || contains_forbidden_diagnostic_content(text, &[])
            {
                return false;
            }
        }

        match self.status {
            LiveProviderStatus::Unconfigured => {
                !self.configured
                    && self.freshness_status == EvidenceFreshnessStatus::Unavailable
                    && self.last_observation_at.is_none()
                    && self.last_success_at.is_none()
                    && self.staleness_seconds.is_none()
            }
            LiveProviderStatus::Healthy => {
                self.configured && self.freshness_status == EvidenceFreshnessStatus::Fresh
            }
            LiveProviderStatus::Stale => {
                self.configured && self.freshness_status == EvidenceFreshnessStatus::Stale
            }
            LiveProviderStatus::Unavailable => {
                self.freshness_status == EvidenceFreshnessStatus::Unavailable
            }
            LiveProviderStatus::Degraded => self.configured,
        }
    }
}

/// Closed-schema wire response for `GET /api/v1/live/providers/status`
/// matching `components.schemas.LiveProvidersStatus` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveProvidersStatus {
    pub mode: LiveOperatingMode,
    pub synthetic_fallback_allowed: bool,
    pub overall_status: LiveOverallStatus,
    pub portfolio_configured: bool,
    pub paid_api_disabled: bool,
    pub conflict_count: u32,
    pub providers: Vec<ProviderHealthSummary>,
    pub remediation: Vec<String>,
    pub generated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archival_cache: Option<ArchivalCacheTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_telemetry: Option<Vec<ProviderHostTelemetry>>,
}

impl LiveProvidersStatus {
    /// Verifies every `contracts/openapi.yaml` `LiveProvidersStatus` invariant
    /// across all nested [`ProviderHealthSummary`] rows.
    pub fn invariants_hold(&self) -> bool {
        if self.synthetic_fallback_allowed
            || !self.paid_api_disabled
            || self.generated_at.trim().is_empty()
        {
            return false;
        }
        let mut seen_providers = BTreeSet::new();
        for provider in &self.providers {
            if !seen_providers.insert(provider.provider_id.as_str()) || !provider.invariants_hold()
            {
                return false;
            }
        }
        for step in &self.remediation {
            if step.trim().is_empty()
                || step.chars().count() > MAX_DIAGNOSTIC_SUMMARY_LEN
                || contains_forbidden_diagnostic_content(step, &[])
            {
                return false;
            }
        }
        if let Some(entries) = &self.host_telemetry {
            for entry in entries {
                if entry.host.trim().is_empty()
                    || entry.host.chars().count() > 253
                    || entry.domain_family.trim().is_empty()
                    || entry.domain_family.chars().count() > 253
                    || entry.effective_rps < 1
                {
                    return false;
                }
            }
        }
        true
    }
}

/// Fail-closed validation errors returned by provider health evaluation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProviderHealthError {
    #[error("invalid provider_id: {reason}")]
    InvalidProviderId { reason: &'static str },

    #[error("duplicate provider_id in health evaluation batch: {provider_id}")]
    DuplicateProviderId { provider_id: String },

    #[error("invalid display_name for provider {provider_id}: {reason}")]
    InvalidDisplayName {
        provider_id: String,
        reason: &'static str,
    },

    #[error("invalid provider_binding_id for provider {provider_id}")]
    InvalidBindingId { provider_id: String },

    #[error("invalid vault_ref for provider {provider_id}")]
    InvalidVaultRef { provider_id: String },
}

/// Payload-free metadata extracted from any [`EvidenceEnvelope<T>`] so health
/// evaluation never inspects or retains private payloads or raw response bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderObservationSignal {
    pub observation_time: Option<DateTime<Utc>>,
    pub retrieved_at: DateTime<Utc>,
    pub freshness_status: EvidenceFreshnessStatus,
    pub cache_status: EvidenceCacheStatus,
    pub staleness_seconds: Option<u64>,
    pub diagnostic_code: Option<String>,
    pub diagnostic_summary: Option<String>,
}

impl ProviderObservationSignal {
    /// Projects an [`EvidenceEnvelope<T>`] into a payload-free health signal.
    pub fn from_envelope<T>(envelope: &EvidenceEnvelope<T>) -> Self {
        Self {
            observation_time: envelope.observation_time,
            retrieved_at: envelope.retrieved_at,
            freshness_status: envelope.freshness_status,
            cache_status: envelope.cache_status,
            staleness_seconds: envelope.staleness_seconds,
            diagnostic_code: envelope.diagnostic_code.clone(),
            diagnostic_summary: envelope.diagnostic_summary.clone(),
        }
    }
}

/// Input specification for evaluating a single live read-only provider.
#[derive(Debug, Clone)]
pub struct ProviderHealthInput {
    pub provider_id: String,
    pub provider_kind: LiveProviderKind,
    pub display_name: String,
    pub endpoint_kind: LiveProviderEndpointKind,
    pub configured: bool,
    pub provider_binding_id: Option<String>,
    pub vault_ref: Option<String>,
    pub default_cache_status: EvidenceCacheStatus,
    /// Optional freshness window used for direct timestamp probes when
    /// `observations` is empty (such as local portfolio or local Anvil probes).
    pub freshness_window: Option<Duration>,
    pub last_observation_at: Option<DateTime<Utc>>,
    pub last_success_at: Option<DateTime<Utc>>,
    pub unreachable: bool,
    pub probe_error_code: Option<String>,
    pub probe_error_summary: Option<String>,
    pub conflict_count: u32,
    pub observations: Vec<ProviderObservationSignal>,
    /// Optional private holding symbols or sensitive tokens to redact if they
    /// ever appear in upstream diagnostic strings.
    pub redacted_terms: Vec<String>,
}

impl ProviderHealthInput {
    /// Creates an unconfigured provider input with safe defaults.
    pub fn unconfigured(
        provider_id: impl Into<String>,
        provider_kind: LiveProviderKind,
        display_name: impl Into<String>,
        endpoint_kind: LiveProviderEndpointKind,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            provider_kind,
            display_name: display_name.into(),
            endpoint_kind,
            configured: false,
            provider_binding_id: None,
            vault_ref: None,
            default_cache_status: EvidenceCacheStatus::NotApplicable,
            freshness_window: None,
            last_observation_at: None,
            last_success_at: None,
            unreachable: false,
            probe_error_code: None,
            probe_error_summary: None,
            conflict_count: 0,
            observations: Vec::new(),
            redacted_terms: Vec::new(),
        }
    }

    /// Creates a configured provider input with safe defaults.
    pub fn configured(
        provider_id: impl Into<String>,
        provider_kind: LiveProviderKind,
        display_name: impl Into<String>,
        endpoint_kind: LiveProviderEndpointKind,
    ) -> Self {
        let mut input = Self::unconfigured(provider_id, provider_kind, display_name, endpoint_kind);
        input.configured = true;
        input
    }
}

/// Evaluates a single live read-only provider into a closed, credential-free
/// [`ProviderHealthSummary`].
pub fn evaluate_provider_health(
    input: &ProviderHealthInput,
    checked_at: DateTime<Utc>,
) -> Result<ProviderHealthSummary, ProviderHealthError> {
    let provider_id = validate_provider_id(input.provider_id.clone()).map_err(|_| {
        ProviderHealthError::InvalidProviderId {
            reason: "provider_id must match ^[a-z][a-z0-9_.-]{0,63}$",
        }
    })?;
    let display_name = validate_display_name(&input.display_name).map_err(|reason| {
        ProviderHealthError::InvalidDisplayName {
            provider_id: provider_id.clone(),
            reason,
        }
    })?;
    if contains_forbidden_diagnostic_content(&display_name, &input.redacted_terms) {
        return Err(ProviderHealthError::InvalidDisplayName {
            provider_id,
            reason: "display_name contains credential-shaped or sensitive content",
        });
    }

    let provider_binding_id = match &input.provider_binding_id {
        Some(raw) => {
            if !is_valid_contract_identifier(raw) {
                return Err(ProviderHealthError::InvalidBindingId { provider_id });
            }
            Some(raw.clone())
        }
        None => None,
    };

    let vault_ref = match &input.vault_ref {
        Some(raw) => {
            if validate_vault_ref(raw).is_err() {
                return Err(ProviderHealthError::InvalidVaultRef { provider_id });
            }
            Some(raw.clone())
        }
        None => None,
    };

    let checked_at_str = format_utc_z(checked_at);

    // Case 1: Unconfigured provider (strictly enforces OpenAPI allOf invariant).
    if !input.configured {
        let code =
            sanitize_diagnostic_code(input.probe_error_code.as_deref(), "provider_unconfigured");
        let summary = controlled_diagnostic_summary(
            LiveProviderStatus::Unconfigured,
            EvidenceCacheStatus::NotApplicable,
            &code,
            "Provider is not configured; live mode will not fall back to synthetic data.",
        );
        return Ok(ProviderHealthSummary {
            provider_id,
            provider_kind: input.provider_kind,
            display_name,
            status: LiveProviderStatus::Unconfigured,
            freshness_status: EvidenceFreshnessStatus::Unavailable,
            cache_status: EvidenceCacheStatus::NotApplicable,
            read_only: true,
            configured: false,
            provider_binding_id,
            vault_ref,
            endpoint_kind: input.endpoint_kind,
            last_observation_at: None,
            last_success_at: None,
            checked_at: checked_at_str,
            staleness_seconds: None,
            conflict_count: 0,
            diagnostic_code: Some(code),
            diagnostic_summary: Some(summary),
            license_class: None,
            redistribution_allowed: None,
            attribution_text: None,
            circuit_breaker_state: None,
            rate_limit_rpm: None,
            daily_quota_used: None,
            daily_quota_limit: None,
        });
    }

    // Case 2: Configured provider with observation signals from adapters.
    if !input.observations.is_empty() {
        return evaluate_from_observations(
            input,
            provider_id,
            display_name,
            provider_binding_id,
            vault_ref,
            checked_at,
            checked_at_str,
        );
    }

    // Case 3: Configured provider without adapter envelopes (direct probe or
    // unreachable endpoint).
    if input.unreachable || input.probe_error_code.is_some() {
        let staleness_seconds = input
            .last_observation_at
            .map(|obs| age_seconds(checked_at, obs));
        let code =
            sanitize_diagnostic_code(input.probe_error_code.as_deref(), "provider_unreachable");
        let summary = controlled_diagnostic_summary(
            LiveProviderStatus::Unavailable,
            input.default_cache_status,
            &code,
            "Provider is unreachable or failed its latest read-only health check.",
        );
        return Ok(ProviderHealthSummary {
            provider_id,
            provider_kind: input.provider_kind,
            display_name,
            status: LiveProviderStatus::Unavailable,
            freshness_status: EvidenceFreshnessStatus::Unavailable,
            cache_status: input.default_cache_status,
            read_only: true,
            configured: true,
            provider_binding_id,
            vault_ref,
            endpoint_kind: input.endpoint_kind,
            last_observation_at: input.last_observation_at.map(format_utc_z),
            last_success_at: input.last_success_at.map(format_utc_z),
            checked_at: checked_at_str,
            staleness_seconds,
            conflict_count: input.conflict_count,
            diagnostic_code: Some(code),
            diagnostic_summary: Some(summary),
            license_class: None,
            redistribution_allowed: None,
            attribution_text: None,
            circuit_breaker_state: None,
            rate_limit_rpm: None,
            daily_quota_used: None,
            daily_quota_limit: None,
        });
    }

    if let Some(obs_time) = input.last_observation_at {
        let staleness = age_seconds(checked_at, obs_time);
        let is_stale = input
            .freshness_window
            .is_some_and(|window| staleness > window.as_secs());
        let (status, freshness_status, diagnostic_code, diagnostic_summary) = if is_stale {
            (
                LiveProviderStatus::Stale,
                EvidenceFreshnessStatus::Stale,
                Some("observation_stale".to_string()),
                Some(controlled_diagnostic_summary(
                    LiveProviderStatus::Stale,
                    input.default_cache_status,
                    "observation_stale",
                    "Latest verified observation exceeds the configured freshness window.",
                )),
            )
        } else if input.conflict_count > 0 {
            (
                LiveProviderStatus::Degraded,
                EvidenceFreshnessStatus::Fresh,
                Some("cross_provider_conflict".to_string()),
                Some(format!(
                    "Provider has {} active cross-provider conflict(s) requiring review.",
                    input.conflict_count
                )),
            )
        } else {
            (
                LiveProviderStatus::Healthy,
                EvidenceFreshnessStatus::Fresh,
                None,
                None,
            )
        };

        let last_success = input.last_success_at.or(Some(obs_time));
        return Ok(ProviderHealthSummary {
            provider_id,
            provider_kind: input.provider_kind,
            display_name,
            status,
            freshness_status,
            cache_status: input.default_cache_status,
            read_only: true,
            configured: true,
            provider_binding_id,
            vault_ref,
            endpoint_kind: input.endpoint_kind,
            last_observation_at: Some(format_utc_z(obs_time)),
            last_success_at: last_success.map(format_utc_z),
            checked_at: checked_at_str,
            staleness_seconds: Some(staleness),
            conflict_count: input.conflict_count,
            diagnostic_code,
            diagnostic_summary,
            license_class: None,
            redistribution_allowed: None,
            attribution_text: None,
            circuit_breaker_state: None,
            rate_limit_rpm: None,
            daily_quota_used: None,
            daily_quota_limit: None,
        });
    }

    // Configured, no observations and no probe timestamp yet.
    Ok(ProviderHealthSummary {
        provider_id,
        provider_kind: input.provider_kind,
        display_name,
        status: LiveProviderStatus::Unavailable,
        freshness_status: EvidenceFreshnessStatus::Unavailable,
        cache_status: input.default_cache_status,
        read_only: true,
        configured: true,
        provider_binding_id,
        vault_ref,
        endpoint_kind: input.endpoint_kind,
        last_observation_at: None,
        last_success_at: input.last_success_at.map(format_utc_z),
        checked_at: checked_at_str,
        staleness_seconds: None,
        conflict_count: input.conflict_count,
        diagnostic_code: Some("provider_not_yet_observed".to_string()),
        diagnostic_summary: Some(
            "Provider is configured but has no verified observations yet.".to_string(),
        ),
        license_class: None,
        redistribution_allowed: None,
        attribution_text: None,
        circuit_breaker_state: None,
        rate_limit_rpm: None,
        daily_quota_used: None,
        daily_quota_limit: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn evaluate_from_observations(
    input: &ProviderHealthInput,
    provider_id: String,
    display_name: String,
    provider_binding_id: Option<String>,
    vault_ref: Option<String>,
    checked_at: DateTime<Utc>,
    checked_at_str: String,
) -> Result<ProviderHealthSummary, ProviderHealthError> {
    let mut has_fresh = false;
    let mut has_stale = false;
    let mut has_unavailable = false;

    let mut latest_observation_at: Option<DateTime<Utc>> = input.last_observation_at;
    let mut latest_success_at: Option<DateTime<Utc>> = input.last_success_at;
    let mut first_diag_code: Option<&str> = None;

    let mut seen_stale_cache = false;
    let mut seen_live_fetch = false;
    let mut seen_cache_hit = false;

    for obs in &input.observations {
        match obs.freshness_status {
            EvidenceFreshnessStatus::Fresh => {
                has_fresh = true;
                latest_success_at = max_dt(latest_success_at, Some(obs.retrieved_at));
            }
            EvidenceFreshnessStatus::Stale => {
                has_stale = true;
                latest_success_at = max_dt(latest_success_at, Some(obs.retrieved_at));
            }
            EvidenceFreshnessStatus::Unavailable => {
                has_unavailable = true;
            }
        }
        latest_observation_at = max_dt(latest_observation_at, obs.observation_time);

        match obs.cache_status {
            EvidenceCacheStatus::StaleCache => seen_stale_cache = true,
            EvidenceCacheStatus::LiveFetch => seen_live_fetch = true,
            EvidenceCacheStatus::CacheHit => seen_cache_hit = true,
            EvidenceCacheStatus::NotApplicable => {}
        }

        if first_diag_code.is_none() && obs.diagnostic_code.is_some() {
            first_diag_code = obs.diagnostic_code.as_deref();
        }
    }

    let cache_status = if seen_stale_cache {
        EvidenceCacheStatus::StaleCache
    } else if seen_cache_hit && !seen_live_fetch {
        EvidenceCacheStatus::CacheHit
    } else if seen_live_fetch {
        EvidenceCacheStatus::LiveFetch
    } else {
        input.default_cache_status
    };

    let probe_failed = input.unreachable || input.probe_error_code.is_some();
    let (status, freshness_status, default_code, default_summary) =
        if !has_fresh && !has_stale && has_unavailable {
            (
                LiveProviderStatus::Unavailable,
                EvidenceFreshnessStatus::Unavailable,
                Some("provider_unavailable"),
                Some("Provider observations are unavailable; no synthetic fallback was used."),
            )
        } else if probe_failed {
            let eff_freshness = if has_stale {
                EvidenceFreshnessStatus::Stale
            } else {
                EvidenceFreshnessStatus::Fresh
            };
            (
                LiveProviderStatus::Degraded,
                eff_freshness,
                Some("provider_unreachable"),
                Some("Provider health probe failed while serving prior cached observations."),
            )
        } else if has_unavailable {
            let eff_freshness = if has_stale {
                EvidenceFreshnessStatus::Stale
            } else {
                EvidenceFreshnessStatus::Fresh
            };
            (
                LiveProviderStatus::Degraded,
                eff_freshness,
                Some("provider_partial_outage"),
                Some("One or more observations from this provider were unavailable."),
            )
        } else if has_stale {
            (
                LiveProviderStatus::Stale,
                EvidenceFreshnessStatus::Stale,
                Some("observation_stale"),
                Some("One or more observations exceed the configured freshness window."),
            )
        } else if input.conflict_count > 0 {
            (
                LiveProviderStatus::Degraded,
                EvidenceFreshnessStatus::Fresh,
                Some("cross_provider_conflict"),
                Some("Provider observations conflict with another configured source."),
            )
        } else {
            (
                LiveProviderStatus::Healthy,
                EvidenceFreshnessStatus::Fresh,
                None,
                None,
            )
        };

    let diagnostic_code = default_code.map(|fallback| {
        sanitize_diagnostic_code(
            input.probe_error_code.as_deref().or(first_diag_code),
            fallback,
        )
    });
    let diagnostic_summary = match (&diagnostic_code, default_summary) {
        (Some(code), Some(fallback)) => Some(controlled_diagnostic_summary(
            status,
            cache_status,
            code,
            fallback,
        )),
        _ => None,
    };

    let staleness_seconds = latest_observation_at.map(|obs| age_seconds(checked_at, obs));

    Ok(ProviderHealthSummary {
        provider_id,
        provider_kind: input.provider_kind,
        display_name,
        status,
        freshness_status,
        cache_status,
        read_only: true,
        configured: true,
        provider_binding_id,
        vault_ref,
        endpoint_kind: input.endpoint_kind,
        last_observation_at: latest_observation_at.map(format_utc_z),
        last_success_at: latest_success_at.map(format_utc_z),
        checked_at: checked_at_str,
        staleness_seconds,
        conflict_count: input.conflict_count,
        diagnostic_code,
        diagnostic_summary,
        license_class: None,
        redistribution_allowed: None,
        attribution_text: None,
        circuit_breaker_state: None,
        rate_limit_rpm: None,
        daily_quota_used: None,
        daily_quota_limit: None,
    })
}

/// Evaluates a list of live providers into the closed `Vec<ProviderHealthSummary>`
/// suitable for `Health.live_providers`.
pub fn evaluate_live_providers(
    inputs: &[ProviderHealthInput],
    provider_conflict_counts: &BTreeMap<String, u32>,
    checked_at: DateTime<Utc>,
) -> Result<Vec<ProviderHealthSummary>, ProviderHealthError> {
    let mut seen = BTreeSet::new();
    let mut summaries = Vec::with_capacity(inputs.len());

    for input in inputs {
        let canonical_id = validate_provider_id(input.provider_id.clone()).map_err(|_| {
            ProviderHealthError::InvalidProviderId {
                reason: "provider_id must match ^[a-z][a-z0-9_.-]{0,63}$",
            }
        })?;
        let mut adjusted = input.clone();
        adjusted.provider_id = canonical_id.clone();
        if let Some(&conflicts) = provider_conflict_counts.get(&canonical_id) {
            adjusted.conflict_count = adjusted.conflict_count.max(conflicts);
        }
        let summary = evaluate_provider_health(&adjusted, checked_at)?;
        if !seen.insert(summary.provider_id.clone()) {
            return Err(ProviderHealthError::DuplicateProviderId {
                provider_id: summary.provider_id,
            });
        }
        summaries.push(summary);
    }

    Ok(summaries)
}

/// Synthesizes the complete closed-schema [`LiveProvidersStatus`] payload for
/// `GET /api/v1/live/providers/status` (and shares `providers` with
/// `Health.live_providers`).
pub fn build_live_providers_status(
    mode: LiveOperatingMode,
    portfolio_configured: bool,
    total_conflict_count: u32,
    inputs: &[ProviderHealthInput],
    provider_conflict_counts: &BTreeMap<String, u32>,
    generated_at: DateTime<Utc>,
) -> Result<LiveProvidersStatus, ProviderHealthError> {
    let providers = evaluate_live_providers(inputs, provider_conflict_counts, generated_at)?;

    let any_configured = providers.iter().any(|p| p.configured);
    let all_healthy = !providers.is_empty()
        && providers
            .iter()
            .all(|p| p.status == LiveProviderStatus::Healthy);

    let overall_status = if !any_configured && !portfolio_configured {
        LiveOverallStatus::Unconfigured
    } else if all_healthy && portfolio_configured && total_conflict_count == 0 {
        LiveOverallStatus::Ok
    } else {
        LiveOverallStatus::Degraded
    };

    let remediation =
        build_remediation_steps(portfolio_configured, total_conflict_count, &providers);

    let status = LiveProvidersStatus {
        mode,
        synthetic_fallback_allowed: false,
        overall_status,
        portfolio_configured,
        paid_api_disabled: true,
        conflict_count: total_conflict_count,
        providers,
        remediation,
        generated_at: format_utc_z(generated_at),
        archival_cache: None,
        host_telemetry: None,
    };
    debug_assert!(status.invariants_hold());
    Ok(status)
}

fn build_remediation_steps(
    portfolio_configured: bool,
    total_conflict_count: u32,
    providers: &[ProviderHealthSummary],
) -> Vec<String> {
    let mut steps = Vec::new();
    if !portfolio_configured {
        steps.push(
            "Import a local portfolio book with `tq portfolio import` before running live Night Wire."
                .to_string(),
        );
    }
    for provider in providers {
        match provider.status {
            LiveProviderStatus::Healthy => {}
            LiveProviderStatus::Unconfigured => {
                if provider.provider_kind != LiveProviderKind::LocalPortfolio
                    || portfolio_configured
                {
                    steps.push(format!(
                        "Configure read-only provider `{}` before relying on its live observations.",
                        provider.provider_id
                    ));
                }
            }
            LiveProviderStatus::Stale => {
                steps.push(format!(
                    "Refresh stale `{}` observations before treating flagged rows as corroborated.",
                    provider.display_name
                ));
            }
            LiveProviderStatus::Unavailable => {
                steps.push(format!(
                    "Verify connectivity and read-only readiness for `{}` (`{}`).",
                    provider.display_name,
                    provider
                        .diagnostic_code
                        .as_deref()
                        .unwrap_or("provider_unavailable")
                ));
            }
            LiveProviderStatus::Degraded => {
                steps.push(format!(
                    "Inspect degraded provider `{}` and resolve partial outages or conflicts.",
                    provider.display_name
                ));
            }
        }
    }
    if total_conflict_count > 0
        && !steps
            .iter()
            .any(|s| s.contains("conflict") || s.contains("corroborated"))
    {
        steps.push(format!(
            "Review {total_conflict_count} active cross-provider conflict(s) in the Night Wire ledger."
        ));
    }
    steps
}

fn max_dt(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn is_valid_diagnostic_code(code: &str) -> bool {
    if code.is_empty() || code.len() > MAX_DIAGNOSTIC_CODE_LEN {
        return false;
    }
    let mut chars = code.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.'))
}

fn sanitize_diagnostic_code(raw: Option<&str>, fallback: &str) -> String {
    if let Some(candidate) = raw {
        let trimmed = candidate.trim();
        if is_valid_diagnostic_code(trimmed)
            && !is_sensitive_param_name(trimmed)
            && !looks_like_secret_value(trimmed)
        {
            return trimmed.to_string();
        }
    }
    fallback.to_string()
}

/// Maps the evaluated aggregate provider status, cache state, and validated
/// diagnostic code to a controlled, credential-free status explanation so raw
/// upstream error strings can never reach the wire and partial outages are
/// never misreported as complete unavailability.
fn controlled_diagnostic_summary(
    status: LiveProviderStatus,
    cache_status: EvidenceCacheStatus,
    code: &str,
    fallback: &str,
) -> String {
    let message = match status {
        LiveProviderStatus::Unconfigured => {
            "Provider is not configured; live mode will not fall back to synthetic data."
        }
        LiveProviderStatus::Degraded => fallback,
        LiveProviderStatus::Stale => match code {
            "consensus_stale" => "Consensus estimate exceeds the configured freshness window.",
            _ if cache_status == EvidenceCacheStatus::StaleCache
                && code.starts_with("stale_cache_fallback.") =>
            {
                "Serving stale cached observations after a transient upstream failure."
            }
            "quote_stale" | "ohlcv_stale" | "observation_stale" => {
                "Latest verified observation exceeds the configured freshness window."
            }
            _ => fallback,
        },
        LiveProviderStatus::Unavailable => match code {
            "provider_unreachable" | "transport_connect_refused" | "transport_timeout" => {
                "Provider endpoint is unreachable or timed out during read-only health check."
            }
            "provider_unavailable" | "upstream_503" | "upstream_5xx" => {
                "Provider observations are unavailable; no synthetic fallback was used."
            }
            "schema_drift_malformed_json"
            | "schema_drift_duplicate_key"
            | "schema_drift_validation_failed" => {
                "Upstream response failed closed-schema validation; no synthetic data was substituted."
            }
            _ => fallback,
        },
        LiveProviderStatus::Healthy => fallback,
    };
    message.chars().take(MAX_DIAGNOSTIC_SUMMARY_LEN).collect()
}

fn validate_display_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 120
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err("display_name must be 1..=120 printable non-blank characters");
    }
    Ok(trimmed.to_string())
}

/// Returns `true` when `text` contains credential-shaped values, raw upstream
/// JSON/HTML bodies, personal home paths, tailnet addresses, or caller-specified
/// private holding terms.
pub(crate) fn contains_forbidden_diagnostic_content(text: &str, redacted_terms: &[String]) -> bool {
    let lower = text.to_ascii_lowercase();

    // Raw JSON/HTML response body fragments or unambiguous secret markers.
    const FORBIDDEN_SUBSTRINGS: &[&str] = &[
        "{\"",
        "[{\"",
        "<html",
        "<!doctype",
        "authorization:",
        "bearer ",
        "x-api-key",
        "api_key=",
        "apikey=",
        "token=",
        "secret=",
        "password=",
        "passwd=",
        "/home/",
        "/users/",
        "c:\\users\\",
        ".ts.net",
        "100.64.",
    ];
    if FORBIDDEN_SUBSTRINGS.iter().any(|pat| lower.contains(pat)) {
        return true;
    }

    // URL userinfo (`://user:pass@host`) across EVERY URL present in `text`.
    for (scheme_idx, _) in lower.match_indices("://") {
        let after_scheme = &lower[scheme_idx + 3..];
        let authority = after_scheme
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')'))
            .next()
            .unwrap_or(after_scheme);
        if authority.contains('@') {
            return true;
        }
    }

    // Token-boundary-aware credential prefixes, `key=val`, `key:val`, and
    // whitespace-separated `key: val` / `key= val` sensitive assignments.
    let raw_tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\''))
        .filter(|t| !t.is_empty())
        .collect();

    let mut prev_sensitive_key = false;
    let mut prev_standalone_sensitive_key = false;
    for raw_token in &raw_tokens {
        let trimmed =
            raw_token.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '{' | '}'));
        if trimmed.is_empty() {
            prev_sensitive_key = false;
            prev_standalone_sensitive_key = false;
            continue;
        }

        // If the previous token was a sensitive key with a trailing delimiter
        // (for example `password: hunter2` or `token: abc123`), reject any
        // non-empty value token that follows it.
        if prev_sensitive_key {
            return true;
        }

        // Handle spaced delimiters such as `password = short` or `token : abc123`.
        if prev_standalone_sensitive_key && matches!(trimmed, "=" | ":") {
            prev_sensitive_key = true;
            prev_standalone_sensitive_key = false;
            continue;
        }
        prev_standalone_sensitive_key = false;

        let clean = trimmed.trim_end_matches(':');
        if has_secret_token_prefix(clean) || looks_like_secret_value(clean) {
            return true;
        }

        // Inline `key=value` or `key:value` assignments.
        if let Some((k, v)) = clean.split_once('=') {
            if is_sensitive_param_name(k) && !v.is_empty() {
                return true;
            }
            if has_secret_token_prefix(v) || looks_like_secret_value(v) {
                return true;
            }
        }
        if let Some((k, v)) = clean.split_once(':') {
            if is_sensitive_param_name(k) && !v.is_empty() {
                return true;
            }
            if has_secret_token_prefix(v) || looks_like_secret_value(v) {
                return true;
            }
        }

        prev_sensitive_key = (trimmed.ends_with(':') || trimmed.ends_with('='))
            && is_sensitive_param_name(trimmed.trim_end_matches([':', '=']));
        if !prev_sensitive_key && is_sensitive_param_name(trimmed) {
            prev_standalone_sensitive_key = true;
        }
    }

    // Caller-supplied private holding symbols or sensitive strings.
    for term in redacted_terms {
        let needle = term.trim();
        if needle.len() >= 2 && lower.contains(&needle.to_ascii_lowercase()) {
            return true;
        }
    }

    false
}

fn has_secret_token_prefix(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.starts_with("sk-")
        || lower.starts_with("ghp_")
        || lower.starts_with("gho_")
        || lower.starts_with("eyj")
}
