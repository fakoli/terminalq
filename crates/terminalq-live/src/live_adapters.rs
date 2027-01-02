//! Opt-in live observation adapter source and SQLite-backed disclosure verifier
//! replacing hardcoded `EmptyLiveObservationSource` and `DenyAllDisclosureVerifier`
//! in live mode (`TQ-106`).
//!
//! Guarantees:
//! - [`OptInLiveObservationSource`] is strictly gated by canonical
//!   `TERMINALQ_LIVE_OPT_IN` (`opt_in == true`); when not opted in, zero sockets
//!   are opened and zero synthetic prices are fabricated.
//! - When opted in and endpoints are configured, fetches real read-only
//!   observations via [`MarketQuotesAdapter`], [`FredMacroAdapter`], and
//!   [`SecEdgarAdapter`] over [`BoundedHttpClient`] + [`AuthPartitionedCache`],
//!   degrading honestly to `stale` / `unavailable` on upstream faults.
//! - [`StoreDisclosureVerifier`] wraps [`SqliteDisclosureVerifier`] lazily
//!   against the live `store.sqlite3` (`disclosure_proposals`, `service_bindings`,
//!   grants, `room_privacy_policies`) and a separate durable single-use
//!   consumption SQLite database, failing closed on missing, unapproved, denied,
//!   expired, revoked, or already-consumed disclosures.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use terminalq_domain::identity::PrincipalId;
use tokio::sync::OnceCell;

use crate::adapters::{
    AdapterRequestContext, DEFAULT_FRED_PROVIDER_ID, DEFAULT_FRED_SERIES,
    DEFAULT_MARKET_QUOTES_PROVIDER_ID, DEFAULT_SEC_EDGAR_PROVIDER_ID, EvidenceCacheStatus,
    EvidenceEnvelope, EvidenceFreshnessStatus, FredAdapterError, FredMacroAdapter,
    FredProviderConfig, LiveProviderEndpointKind, LiveProviderKind, MarketQuoteError,
    MarketQuotesAdapter, MarketQuotesProviderConfig, ProviderAuth, SecEdgarAdapter,
    SecEdgarAdapterError, SecEdgarProviderConfig, SecFormType,
};
use crate::cache::RevocationBus;
use crate::conflict_ledger::LiveObservationBatch;
use crate::disclosure::{
    DisclosureCheckRequest, DisclosureDenial, DisclosureFuture, DisclosureVerifier,
    SqliteDisclosureVerifier, VerifiedDisclosureApproval,
};
use crate::http_client::{BoundedHttpClient, HttpClientConfig};
use crate::live_policy::parse_live_opt_in;
use crate::provider_health::{ProviderHealthInput, ProviderObservationSignal};
use terminalq_finance::EvidenceSourceKind;

/// Maximum distinct portfolio symbols queried per live observation refresh.
const MAX_OBSERVED_SYMBOLS_PER_FETCH: usize = 20;

/// Configuration for opt-in live financial data adapters (`MarketQuotesAdapter`,
/// `FredMacroAdapter`, `SecEdgarAdapter`).
///
/// Never stores literal API keys or reads ambient `*_API_KEY` variables.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveObservationAdaptersConfig {
    /// Canonical `TERMINALQ_LIVE_OPT_IN` gate (`true` iff exact `"1"`).
    /// When `false`, zero external/loopback adapter fetches are executed.
    pub opt_in: bool,
    /// Optional read-only Market Quotes & 1Y OHLCV base URL.
    pub market_quotes_base_url: Option<String>,
    /// Optional read-only FRED Macro base URL.
    pub fred_base_url: Option<String>,
    /// Optional explicit FRED authentication (loaded from a private `0600` file,
    /// never from ambient `*_API_KEY` environment variables).
    pub fred_auth: ProviderAuth,
    /// Optional explicit BLS registered-key authentication (private `0600` file).
    pub bls_auth: ProviderAuth,
    /// True when BLS was explicitly disabled in config or `TERMINALQ_BLS_KEY_FILE`
    /// failed validation (prevents silently falling back to keyless mode).
    pub bls_disabled: bool,
    /// Optional explicit BEA API key authentication (private `0600` file).
    pub bea_auth: ProviderAuth,
    /// Optional explicit EIA API key authentication (private `0600` file).
    pub eia_auth: ProviderAuth,
    /// Optional FRED macro series list (defaults to [`DEFAULT_FRED_SERIES`]).
    pub fred_series: Vec<String>,
    /// Optional read-only SEC EDGAR filings & consensus base URL.
    pub sec_edgar_base_url: Option<String>,
    /// Whether loopback `http://127.0.0.1:<port>` endpoints are allowed for
    /// read-only adapters (useful for local proxies and loopback integration tests).
    pub allow_loopback_http: bool,
    /// Optional live model identifier override from `home/live/config.toml`.
    pub model_id: Option<String>,
}

impl LiveObservationAdaptersConfig {
    /// Creates a fail-closed disabled configuration (`opt_in = false`).
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Creates a configuration from an explicit raw `TERMINALQ_LIVE_OPT_IN` string
    /// using the canonical [`parse_live_opt_in`] truth table.
    pub fn from_opt_in_value(raw_opt_in: Option<&str>) -> Self {
        Self {
            opt_in: parse_live_opt_in(raw_opt_in),
            ..Self::default()
        }
    }

    /// Returns `true` when `opt_in` is enabled and at least one read-only
    /// adapter endpoint is configured.
    pub fn has_any_configured_adapter(&self) -> bool {
        self.opt_in
            && (self.market_quotes_base_url.is_some()
                || self.fred_base_url.is_some()
                || self.sec_edgar_base_url.is_some())
    }

    /// Returns the explicit FRED `api_key` value when configured via
    /// `ProviderAuth::QueryParam { name: "api_key", .. }`.
    pub fn fred_api_key(&self) -> Option<&str> {
        query_param_auth_value(&self.fred_auth, "api_key")
    }

    /// Returns the explicit BLS `registrationkey` value when configured via
    /// `ProviderAuth::QueryParam { name: "registrationkey", .. }` and not disabled.
    pub fn bls_api_key(&self) -> Option<&str> {
        if self.bls_disabled {
            return None;
        }
        query_param_auth_value(&self.bls_auth, "registrationkey")
    }

    /// Returns the explicit BEA `UserID` value when configured via
    /// `ProviderAuth::QueryParam { name: "UserID", .. }`.
    pub fn bea_api_key(&self) -> Option<&str> {
        query_param_auth_value(&self.bea_auth, "UserID")
    }

    /// Returns the explicit EIA `api_key` value when configured via
    /// `ProviderAuth::QueryParam { name: "api_key", .. }`.
    pub fn eia_api_key(&self) -> Option<&str> {
        query_param_auth_value(&self.eia_auth, "api_key")
    }
}

fn query_param_auth_value<'a>(auth: &'a ProviderAuth, expected_name: &str) -> Option<&'a str> {
    match auth {
        ProviderAuth::QueryParam { name, value } if name == expected_name => Some(value.as_str()),
        _ => None,
    }
}

/// Real opt-in live observation source backed by [`MarketQuotesAdapter`],
/// [`FredMacroAdapter`], and [`SecEdgarAdapter`].
///
/// Strictly gated by `opt_in`: when `opt_in == false`, returns an empty
/// [`LiveObservationBatch`] without opening any socket or fabricating prices.
#[derive(Clone)]
pub struct OptInLiveObservationSource {
    config: LiveObservationAdaptersConfig,
    cache_revocation_bus: Arc<RevocationBus>,
    market_quotes: Option<Arc<MarketQuotesAdapter>>,
    fred_macro: Option<Arc<FredMacroAdapter>>,
    sec_edgar: Option<Arc<SecEdgarAdapter>>,
}

impl fmt::Debug for OptInLiveObservationSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OptInLiveObservationSource")
            .field("opt_in", &self.config.opt_in)
            .field("market_quotes_configured", &self.market_quotes.is_some())
            .field("fred_macro_configured", &self.fred_macro.is_some())
            .field("sec_edgar_configured", &self.sec_edgar.is_some())
            .finish()
    }
}

impl OptInLiveObservationSource {
    /// Builds an opt-in live observation source from `config`.
    ///
    /// When `config.opt_in == false`, no HTTP clients or adapters are
    /// constructed and all fetches fail closed returning empty batches.
    pub fn new(
        config: LiveObservationAdaptersConfig,
        cache_revocation_bus: Arc<RevocationBus>,
    ) -> Self {
        if !config.opt_in {
            return Self {
                config,
                cache_revocation_bus,
                market_quotes: None,
                fred_macro: None,
                sec_edgar: None,
            };
        }

        let http_cfg = HttpClientConfig {
            allow_loopback_http: config.allow_loopback_http,
            ..HttpClientConfig::default()
        };

        let market_quotes = config
            .market_quotes_base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .and_then(|base_url| {
                let http = BoundedHttpClient::new(http_cfg.clone()).ok()?;
                let provider_cfg = MarketQuotesProviderConfig::new(
                    DEFAULT_MARKET_QUOTES_PROVIDER_ID,
                    "Market Quotes & 1Y OHLCV",
                    base_url,
                );
                MarketQuotesAdapter::new(http, provider_cfg, Arc::clone(&cache_revocation_bus))
                    .ok()
                    .map(Arc::new)
            });

        let fred_macro = config
            .fred_base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .and_then(|base_url| {
                let http = BoundedHttpClient::new(http_cfg.clone()).ok()?;
                let mut provider_cfg =
                    FredProviderConfig::new("FRED Macro Series (DGS10/DFF/DTWEXBGS)", base_url);
                provider_cfg.auth = config.fred_auth.clone();
                if !config.fred_series.is_empty() {
                    provider_cfg.configured_series = config.fred_series.clone();
                } else {
                    provider_cfg.configured_series = DEFAULT_FRED_SERIES
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect();
                }
                FredMacroAdapter::new(http, provider_cfg, Arc::clone(&cache_revocation_bus))
                    .ok()
                    .map(Arc::new)
            });

        let sec_edgar = config
            .sec_edgar_base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .and_then(|base_url| {
                let http = BoundedHttpClient::new(http_cfg).ok()?;
                let provider_cfg =
                    SecEdgarProviderConfig::new("SEC EDGAR Filings & Consensus", base_url);
                SecEdgarAdapter::new(http, provider_cfg, Arc::clone(&cache_revocation_bus))
                    .ok()
                    .map(Arc::new)
            });

        Self {
            config,
            cache_revocation_bus,
            market_quotes,
            fred_macro,
            sec_edgar,
        }
    }

    /// Returns whether live opt-in is enabled on this source.
    pub const fn is_opted_in(&self) -> bool {
        self.config.opt_in
    }

    /// Returns the adapter configuration backing this source.
    pub const fn config(&self) -> &LiveObservationAdaptersConfig {
        &self.config
    }

    /// Returns the shared cache [`RevocationBus`] attached to all active adapters.
    pub const fn cache_revocation_bus(&self) -> &Arc<RevocationBus> {
        &self.cache_revocation_bus
    }

    /// Returns whether the Market Quotes adapter is configured and active.
    pub fn has_market_quotes(&self) -> bool {
        self.market_quotes.is_some()
    }

    /// Returns whether the FRED Macro adapter is configured and active.
    pub fn has_fred_macro(&self) -> bool {
        self.fred_macro.is_some()
    }

    /// Returns whether the SEC EDGAR adapter is configured and active.
    pub fn has_sec_edgar(&self) -> bool {
        self.sec_edgar.is_some()
    }

    /// Builds initial [`ProviderHealthInput`] entries for every adapter that is
    /// genuinely configured and opted in.
    ///
    /// Leaves `last_observation_at` and `last_success_at` as `None` so
    /// [`crate::provider_health::evaluate_provider_health`] honestly reports
    /// `Unavailable` (`diagnostic_code: "provider_not_yet_observed"`) until a
    /// real fetch succeeds (never falsely claiming unprobed adapters are `Healthy`).
    pub fn configured_provider_health_inputs(
        &self,
        _now: DateTime<Utc>,
    ) -> Vec<ProviderHealthInput> {
        if !self.config.opt_in {
            return Vec::new();
        }
        let mut inputs = Vec::new();
        if self.market_quotes.is_some() {
            inputs.push(ProviderHealthInput::configured(
                DEFAULT_MARKET_QUOTES_PROVIDER_ID,
                LiveProviderKind::MarketQuotes,
                "Market Quotes & 1Y OHLCV",
                LiveProviderEndpointKind::ExternalReadonly,
            ));
        }
        if self.fred_macro.is_some() {
            inputs.push(ProviderHealthInput::configured(
                DEFAULT_FRED_PROVIDER_ID,
                LiveProviderKind::MacroFred,
                "FRED Macro Series (DGS10/DFF/DTWEXBGS)",
                LiveProviderEndpointKind::ExternalReadonly,
            ));
        }
        if self.sec_edgar.is_some() {
            inputs.push(ProviderHealthInput::configured(
                DEFAULT_SEC_EDGAR_PROVIDER_ID,
                LiveProviderKind::SecEdgar,
                "SEC EDGAR Filings & Consensus",
                LiveProviderEndpointKind::ExternalReadonly,
            ));
        }
        inputs
    }

    /// Builds updated [`ProviderHealthInput`] entries derived from the actual
    /// fetched envelopes (including fail-closed `Unavailable` error envelopes)
    /// in `batch`.
    pub fn provider_health_inputs_from_batch(
        &self,
        batch: &LiveObservationBatch,
        now: DateTime<Utc>,
    ) -> Vec<ProviderHealthInput> {
        if !self.config.opt_in {
            return Vec::new();
        }
        let mut out = Vec::new();

        if self.market_quotes.is_some() && !batch.quotes.is_empty() {
            let mut input = ProviderHealthInput::configured(
                DEFAULT_MARKET_QUOTES_PROVIDER_ID,
                LiveProviderKind::MarketQuotes,
                "Market Quotes & 1Y OHLCV",
                LiveProviderEndpointKind::ExternalReadonly,
            );
            input.observations = batch
                .quotes
                .iter()
                .map(ProviderObservationSignal::from_envelope)
                .collect();
            if input
                .observations
                .iter()
                .all(|o| o.freshness_status == EvidenceFreshnessStatus::Unavailable)
            {
                input.unreachable = true;
                input.probe_error_code = input
                    .observations
                    .iter()
                    .find_map(|o| o.diagnostic_code.clone())
                    .or_else(|| Some("market_quotes_unavailable".to_owned()));
            } else {
                input.last_success_at = Some(now);
            }
            out.push(input);
        }

        if self.fred_macro.is_some() && !batch.macro_series.is_empty() {
            let mut input = ProviderHealthInput::configured(
                DEFAULT_FRED_PROVIDER_ID,
                LiveProviderKind::MacroFred,
                "FRED Macro Series (DGS10/DFF/DTWEXBGS)",
                LiveProviderEndpointKind::ExternalReadonly,
            );
            input.observations = batch
                .macro_series
                .iter()
                .map(ProviderObservationSignal::from_envelope)
                .collect();
            if input
                .observations
                .iter()
                .all(|o| o.freshness_status == EvidenceFreshnessStatus::Unavailable)
            {
                input.unreachable = true;
                input.probe_error_code = input
                    .observations
                    .iter()
                    .find_map(|o| o.diagnostic_code.clone())
                    .or_else(|| Some("fred_macro_unavailable".to_owned()));
            } else {
                input.last_success_at = Some(now);
            }
            out.push(input);
        }

        if self.sec_edgar.is_some()
            && (!batch.sec_filings.is_empty() || !batch.consensus_estimates.is_empty())
        {
            let mut input = ProviderHealthInput::configured(
                DEFAULT_SEC_EDGAR_PROVIDER_ID,
                LiveProviderKind::SecEdgar,
                "SEC EDGAR Filings & Consensus",
                LiveProviderEndpointKind::ExternalReadonly,
            );
            for env in &batch.sec_filings {
                input
                    .observations
                    .push(ProviderObservationSignal::from_envelope(env));
            }
            for env in &batch.consensus_estimates {
                input
                    .observations
                    .push(ProviderObservationSignal::from_envelope(env));
            }
            if input
                .observations
                .iter()
                .all(|o| o.freshness_status == EvidenceFreshnessStatus::Unavailable)
            {
                input.unreachable = true;
                input.probe_error_code = input
                    .observations
                    .iter()
                    .find_map(|o| o.diagnostic_code.clone())
                    .or_else(|| Some("sec_edgar_unavailable".to_owned()));
            } else {
                input.last_success_at = Some(now);
            }
            out.push(input);
        }

        out
    }

    /// Fetches real read-only observations for `symbols` when `opt_in == true`
    /// without a bound `ServiceBinding`.
    ///
    /// Fails closed (returning an empty [`LiveObservationBatch`] with zero
    /// network traffic) when `opt_in == false`. Never synthesizes fake prices.
    pub async fn fetch_observations(
        &self,
        owner_principal_id: &PrincipalId,
        policy_version: u64,
        symbols: &[String],
        now: DateTime<Utc>,
    ) -> LiveObservationBatch {
        self.fetch_observations_for_binding(owner_principal_id, None, policy_version, symbols, now)
            .await
    }

    /// Fetches real read-only observations for `symbols` scoped to
    /// `(owner_principal_id, service_binding_id, policy_version)` when
    /// `opt_in == true`.
    ///
    /// Adapter errors (such as revocation, cache, or configuration faults) are
    /// recorded as explicit fail-closed [`EvidenceFreshnessStatus::Unavailable`]
    /// envelopes so callers and health registries always observe failures
    /// instead of retaining stale `Healthy` status.
    pub async fn fetch_observations_for_binding(
        &self,
        owner_principal_id: &PrincipalId,
        service_binding_id: Option<&str>,
        policy_version: u64,
        symbols: &[String],
        now: DateTime<Utc>,
    ) -> LiveObservationBatch {
        if !self.config.opt_in {
            return LiveObservationBatch::new();
        }

        let effective_pv = policy_version.max(1);
        let ctx = match service_binding_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(binding_id) => AdapterRequestContext::for_binding(
                owner_principal_id.clone(),
                binding_id,
                effective_pv,
                now,
            ),
            None => AdapterRequestContext::without_binding(
                owner_principal_id.clone(),
                effective_pv,
                now,
            ),
        };

        let mut normalized_symbols = BTreeSet::new();
        for raw in symbols {
            let trimmed = raw.trim().to_ascii_uppercase();
            if trimmed.is_empty() || trimmed == "CASH" {
                continue;
            }
            normalized_symbols.insert(trimmed);
            if normalized_symbols.len() >= MAX_OBSERVED_SYMBOLS_PER_FETCH {
                break;
            }
        }

        let mut batch = LiveObservationBatch::new();

        if let Some(ref quotes_adapter) = self.market_quotes {
            let locator = self
                .config
                .market_quotes_base_url
                .as_deref()
                .unwrap_or("https://quotes.invalid")
                .trim_end_matches('/')
                .to_owned();
            for symbol in &normalized_symbols {
                match quotes_adapter.fetch_quote(&ctx, symbol).await {
                    Ok(env) => batch.quotes.push(env),
                    Err(err) => {
                        let (code, summary) = classify_market_quote_error(&err);
                        batch.quotes.push(build_adapter_error_envelope(
                            "quote",
                            DEFAULT_MARKET_QUOTES_PROVIDER_ID,
                            LiveProviderKind::MarketQuotes,
                            "Market Quotes & 1Y OHLCV",
                            EvidenceSourceKind::MarketData,
                            &locator,
                            &format!("symbol={symbol}"),
                            now,
                            code,
                            summary,
                        ));
                    }
                }
            }
        }

        if let Some(ref fred_adapter) = self.fred_macro {
            let locator = self
                .config
                .fred_base_url
                .as_deref()
                .unwrap_or("https://fred.invalid")
                .trim_end_matches('/')
                .to_owned();
            match fred_adapter.fetch_configured_series(&ctx).await {
                Ok(series_envelopes) => batch.macro_series.extend(series_envelopes),
                Err(err) => {
                    let (code, summary) = classify_fred_error(&err);
                    batch.macro_series.push(build_adapter_error_envelope(
                        "fred",
                        DEFAULT_FRED_PROVIDER_ID,
                        LiveProviderKind::MacroFred,
                        "FRED Macro Series (DGS10/DFF/DTWEXBGS)",
                        EvidenceSourceKind::MarketData,
                        &locator,
                        "series=configured",
                        now,
                        code,
                        summary,
                    ));
                }
            }
        }

        if let Some(ref sec_adapter) = self.sec_edgar {
            let locator = self
                .config
                .sec_edgar_base_url
                .as_deref()
                .unwrap_or("https://sec.invalid")
                .trim_end_matches('/')
                .to_owned();
            for symbol in &normalized_symbols {
                match sec_adapter
                    .fetch_filings(&ctx, symbol, &SecFormType::ALL)
                    .await
                {
                    Ok(env) => batch.sec_filings.push(env),
                    Err(err) => {
                        let (code, summary) = classify_sec_error(&err);
                        batch.sec_filings.push(build_adapter_error_envelope(
                            "sec_filings",
                            DEFAULT_SEC_EDGAR_PROVIDER_ID,
                            LiveProviderKind::SecEdgar,
                            "SEC EDGAR Filings & Consensus",
                            EvidenceSourceKind::Filing,
                            &locator,
                            &format!("endpoint=filings&symbol={symbol}"),
                            now,
                            code,
                            summary,
                        ));
                    }
                }
                match sec_adapter
                    .fetch_consensus_estimate(&ctx, symbol, None)
                    .await
                {
                    Ok(env) => batch.consensus_estimates.push(env),
                    Err(err) => {
                        let (code, summary) = classify_sec_error(&err);
                        batch.consensus_estimates.push(build_adapter_error_envelope(
                            "sec_consensus",
                            DEFAULT_SEC_EDGAR_PROVIDER_ID,
                            LiveProviderKind::SecEdgar,
                            "SEC EDGAR Filings & Consensus",
                            EvidenceSourceKind::Filing,
                            &locator,
                            &format!("endpoint=consensus&symbol={symbol}"),
                            now,
                            code,
                            summary,
                        ));
                    }
                }
            }
        }

        batch
    }
}

fn classify_market_quote_error(err: &MarketQuoteError) -> (&'static str, String) {
    match err {
        MarketQuoteError::Revoked { .. } => (
            "adapter_revoked",
            "Market quotes access denied because principal, binding, or policy was revoked."
                .to_owned(),
        ),
        MarketQuoteError::Cache(_) => (
            "adapter_cache_error",
            "Market quotes cache operation failed closed.".to_owned(),
        ),
        MarketQuoteError::InvalidSymbol { .. } => (
            "adapter_invalid_symbol",
            "Market quotes rejected an invalid ticker symbol.".to_owned(),
        ),
        MarketQuoteError::InvalidConfig { .. } => (
            "adapter_invalid_config",
            "Market quotes adapter configuration is invalid.".to_owned(),
        ),
    }
}

fn classify_fred_error(err: &FredAdapterError) -> (&'static str, String) {
    match err {
        FredAdapterError::Revoked { .. } => (
            "adapter_revoked",
            "FRED macro access denied because principal, binding, or policy was revoked."
                .to_owned(),
        ),
        FredAdapterError::Cache(_) => (
            "adapter_cache_error",
            "FRED macro cache operation failed closed.".to_owned(),
        ),
        FredAdapterError::UnconfiguredSeries { .. } | FredAdapterError::InvalidSeriesId { .. } => (
            "adapter_invalid_series",
            "FRED macro adapter rejected an invalid or unconfigured series ID.".to_owned(),
        ),
        FredAdapterError::InvalidConfig { .. } => (
            "adapter_invalid_config",
            "FRED macro adapter configuration is invalid.".to_owned(),
        ),
    }
}

fn classify_sec_error(err: &SecEdgarAdapterError) -> (&'static str, String) {
    match err {
        SecEdgarAdapterError::Revoked { .. } => (
            "adapter_revoked",
            "SEC EDGAR access denied because principal, binding, or policy was revoked.".to_owned(),
        ),
        SecEdgarAdapterError::Cache(_) => (
            "adapter_cache_error",
            "SEC EDGAR cache operation failed closed.".to_owned(),
        ),
        SecEdgarAdapterError::InvalidSymbol { .. }
        | SecEdgarAdapterError::InvalidFiscalPeriod { .. } => (
            "adapter_invalid_query",
            "SEC EDGAR adapter rejected an invalid query parameter.".to_owned(),
        ),
        SecEdgarAdapterError::InvalidConfig { .. } => (
            "adapter_invalid_config",
            "SEC EDGAR adapter configuration is invalid.".to_owned(),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_adapter_error_envelope<T>(
    prefix: &str,
    provider_id: &str,
    provider_kind: LiveProviderKind,
    source_name: &str,
    source_kind: EvidenceSourceKind,
    locator: &str,
    query: &str,
    retrieved_at: DateTime<Utc>,
    diagnostic_code: &str,
    diagnostic_summary: String,
) -> EvidenceEnvelope<T> {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b"|");
    hasher.update(provider_id.as_bytes());
    hasher.update(b"|");
    hasher.update(query.as_bytes());
    hasher.update(b"|");
    hasher.update(diagnostic_code.as_bytes());
    hasher.update(b"|");
    hasher.update(retrieved_at.to_rfc3339().as_bytes());
    let digest = crate::portfolio_ingest::hex_lower(&hasher.finalize());
    EvidenceEnvelope {
        evidence_id: format!("ev_{prefix}_err_{}", &digest[..12]),
        provider_id: provider_id.to_owned(),
        provider_kind,
        source_name: source_name.to_owned(),
        source_kind,
        locator: locator.to_owned(),
        query: query.to_owned(),
        observation_time: None,
        retrieved_at,
        freshness_status: EvidenceFreshnessStatus::Unavailable,
        cache_status: EvidenceCacheStatus::NotApplicable,
        staleness_seconds: None,
        diagnostic_code: Some(diagnostic_code.to_owned()),
        diagnostic_summary: Some(diagnostic_summary),
        payload: None,
    }
}

/// Real SQLite-backed [`DisclosureVerifier`] wired against `terminalq-store`'s
/// `disclosure_proposals`, `service_bindings`, `privacy_policy_epochs`,
/// `service_binding_bot_grants`, `service_binding_room_grants`, and
/// `room_privacy_policies` tables plus a dedicated durable single-use
/// consumption SQLite database (`TQ-106`).
///
/// Supports synchronous construction from paths (lazy async initialization on
/// first verification) as well as eager construction from existing SQLite pools.
/// Fails closed if the store database is missing, synthetic (`room_night_wire`),
/// or if any approval/grant/binding/expiry/single-use check fails.
#[derive(Clone)]
pub struct StoreDisclosureVerifier {
    backend: StoreDisclosureBackend,
}

#[derive(Clone)]
enum StoreDisclosureBackend {
    Eager(SqliteDisclosureVerifier),
    Lazy {
        store_db_path: PathBuf,
        consumption_db_path: PathBuf,
        initialized: Arc<OnceCell<SqliteDisclosureVerifier>>,
    },
}

impl fmt::Debug for StoreDisclosureVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.backend {
            StoreDisclosureBackend::Eager(_) => f
                .debug_struct("StoreDisclosureVerifier")
                .field("mode", &"eager")
                .finish(),
            StoreDisclosureBackend::Lazy {
                store_db_path,
                consumption_db_path,
                initialized,
            } => f
                .debug_struct("StoreDisclosureVerifier")
                .field("mode", &"lazy")
                .field("store_db_path", store_db_path)
                .field("consumption_db_path", consumption_db_path)
                .field("initialized", &initialized.initialized())
                .finish(),
        }
    }
}

impl StoreDisclosureVerifier {
    /// Creates a lazy SQLite-backed disclosure verifier pointing at the
    /// isolated live `store.sqlite3` (read-only) and a separate durable
    /// single-use consumption SQLite database.
    pub fn new(store_db_path: PathBuf, consumption_db_path: PathBuf) -> Self {
        Self {
            backend: StoreDisclosureBackend::Lazy {
                store_db_path,
                consumption_db_path,
                initialized: Arc::new(OnceCell::new()),
            },
        }
    }

    /// Creates an eager SQLite-backed disclosure verifier from an existing
    /// migrated `terminalq-store` pool (queried read-only) and a separate
    /// consumption ledger pool.
    pub fn from_pools(store_pool: SqlitePool, consumption_pool: SqlitePool) -> Self {
        Self {
            backend: StoreDisclosureBackend::Eager(SqliteDisclosureVerifier::new(
                store_pool,
                consumption_pool,
            )),
        }
    }

    /// Opens an eager SQLite-backed disclosure verifier directly from
    /// `store_pool` and a dedicated `consumption_db_path`.
    pub async fn open_with_consumption_db(
        store_pool: SqlitePool,
        consumption_db_path: &Path,
    ) -> Result<Self, DisclosureDenial> {
        ensure_private_parent_dir(consumption_db_path)?;
        let verifier =
            SqliteDisclosureVerifier::open_with_consumption_db(store_pool, consumption_db_path)
                .await?;
        tighten_private_file(consumption_db_path);
        Ok(Self {
            backend: StoreDisclosureBackend::Eager(verifier),
        })
    }

    async fn resolve(&self) -> Result<&SqliteDisclosureVerifier, DisclosureDenial> {
        match &self.backend {
            StoreDisclosureBackend::Eager(verifier) => Ok(verifier),
            StoreDisclosureBackend::Lazy {
                store_db_path,
                consumption_db_path,
                initialized,
            } => {
                initialized
                    .get_or_try_init(|| async move {
                        if !store_db_path.is_file() {
                            return Err(DisclosureDenial::StorageError {
                                detail: "live disclosure store database does not exist".to_string(),
                            });
                        }
                        let store_opts = SqliteConnectOptions::new()
                            .filename(store_db_path)
                            .create_if_missing(false)
                            .read_only(true);
                        let store_pool = SqlitePoolOptions::new()
                            .max_connections(2)
                            .connect_with(store_opts)
                            .await
                            .map_err(|err| DisclosureDenial::StorageError {
                                detail: err.to_string(),
                            })?;

                        // Reject synthetic Night Wire stores fail-closed.
                        let has_rooms: i64 = sqlx::query_scalar(
                            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'rooms'",
                        )
                        .fetch_one(&store_pool)
                        .await
                        .unwrap_or(0);
                        if has_rooms > 0 {
                            let synthetic_count: i64 = sqlx::query_scalar(
                                "SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'",
                            )
                            .fetch_one(&store_pool)
                            .await
                            .unwrap_or(1);
                            if synthetic_count > 0 {
                                store_pool.close().await;
                                return Err(DisclosureDenial::StorageError {
                                    detail: "refusing to verify live disclosures against synthetic store"
                                        .to_string(),
                                });
                            }
                        }

                        ensure_private_parent_dir(consumption_db_path)?;
                        let verifier = SqliteDisclosureVerifier::open_with_consumption_db(
                            store_pool,
                            consumption_db_path,
                        )
                        .await?;
                        tighten_private_file(consumption_db_path);
                        Ok(verifier)
                    })
                    .await
            }
        }
    }
}

impl DisclosureVerifier for StoreDisclosureVerifier {
    fn verify_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        Box::pin(async move {
            let verifier = self.resolve().await?;
            verifier.verify_approval(request).await
        })
    }

    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        Box::pin(async move {
            let verifier = self.resolve().await?;
            verifier.verify_and_consume_approval(request).await
        })
    }
}

fn ensure_private_parent_dir(path: &Path) -> Result<(), DisclosureDenial> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| DisclosureDenial::StorageError {
            detail: err.to_string(),
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

fn tighten_private_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}
