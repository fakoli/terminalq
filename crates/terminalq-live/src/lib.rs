//! Schema-validated live portfolio, target-mix, and watchlist ingestion with
//! isolated live-store persistence for TerminalQ.
//!
//! Live mode fails closed on malformed, incomplete, oversized, symlink-escaped,
//! or unconfigured local books and never falls back to synthetic demo holdings.

#![forbid(unsafe_code)]

pub mod adapters;
pub mod archival_cache;
pub mod cache;
pub mod catalysts;
pub mod conflict_ledger;
pub mod disclosure;
pub mod doc_extract;
pub mod fx;
pub mod grounding;
pub mod http_client;
pub mod live_adapters;
pub mod live_policy;
pub mod live_smoke;
pub mod optional_provider;
pub mod orchestrator;
pub mod portfolio_ingest;
pub mod portfolio_store;
pub mod prompts;
pub mod provider_health;
pub mod quota_store;
pub mod rate_limit;
pub mod revocation;
pub mod watchlist_ingest;

/// Short identifier of the live crate used in diagnostics and workspace checks.
pub const CRATE_NAME: &str = "terminalq-live";

/// Default maximum UTF-8 payload size accepted for local portfolio, target-mix,
/// and watchlist files (2 MiB).
pub const DEFAULT_MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

pub use adapters::{
    AdapterRequestContext, DEFAULT_MARKET_QUOTES_PROVIDER_ID, DEFAULT_OHLCV_CACHE_TTL,
    DEFAULT_OHLCV_FRESHNESS_WINDOW, DEFAULT_QUOTE_CACHE_TTL, DEFAULT_QUOTE_FRESHNESS_WINDOW,
    EvidenceCacheStatus, EvidenceEnvelope, EvidenceFreshnessStatus, LiveProviderEndpointKind,
    LiveProviderKind, LiveProviderStatus, MarketQuote, MarketQuoteComparison, MarketQuoteError,
    MarketQuoteParseError, MarketQuotesAdapter, MarketQuotesProviderConfig, OhlcvBar, OhlcvSeries,
    ProviderAuth, parse_ohlcv_1y_json, parse_quote_json,
};
pub use archival_cache::{
    ArchivalCache, ArchivalCacheError, ArchivalCacheStats, ArchivalEntryMeta, ArchivalLookup,
    CacheTier, DEFAULT_ARCHIVAL_CACHE_CAP_BYTES, MAX_SINGLE_CACHE_ENTRY_BYTES, PutOptions,
};
pub use cache::{
    AdapterCacheKey, AuthPartitionedCache, CacheError, CacheLookup, DEFAULT_MAX_CACHE_ENTRIES,
    RevocationBus, RevocationEvent, RevocationReason,
};
pub use catalysts::{
    ByoCatalystInput, CatalystCategory, CatalystConfidence, CatalystError, CatalystEvent,
    CatalystFeed, CatalystFeedMode, CatalystFeedRequest, CatalystTickerOrigin,
    DEFAULT_CATALYST_HORIZON_DAYS, HistoricalSecFiling, MAX_CATALYST_HORIZON_DAYS,
    MAX_CATALYST_ITEMS, MAX_WATCHED_TICKERS, MIN_CATALYST_HORIZON_DAYS, RecommendedWorkflow,
    SYNTHETIC_CATALYSTS_NOW_RFC3339, SYNTHETIC_DEFAULT_WATCHED_TICKERS, build_catalyst_feed,
    catalysts_from_release_calendar, estimate_next_sec_filing_window, format_utc_rfc3339,
    normalize_validated_ticker, parse_byo_calendar_json, parse_rfc3339_utc,
    synthetic_official_release_calendar, synthetic_sec_filing_history,
};
pub use conflict_ledger::{
    ConflictKind, ConflictLedgerConfig, ConflictLedgerError, ConflictLedgerReport,
    DEFAULT_EPS_CONFLICT_THRESHOLD, DEFAULT_LIVE_LEDGER_NOTE, DEFAULT_MACRO_CONFLICT_TOLERANCE,
    DEFAULT_QUOTE_TOLERANCE_BPS, DetectedConflict, LedgerArtifactStatus, LiveLedgerArtifact,
    LiveObservationBatch, aggregate_conflict_ledger,
};
pub use disclosure::{
    DenyAllDisclosureVerifier, DisclosureBarrier, DisclosureCheckRequest, DisclosureDenial,
    DisclosureFuture, DisclosureGateOutcome, DisclosureVerifier, InMemoryDisclosureRecord,
    InMemoryDisclosureVerifier, LiveAccessContext, LiveBriefingHistory, LiveBriefingStatus,
    LiveBriefingVersion, MAX_DISCLOSURE_PROPOSED_SUMMARY_LEN, ObservedFetchRecord,
    PendingDisclosureRequirement, PublicationVisibility, SqliteDisclosureVerifier,
    VerifiedDisclosureApproval, canonical_disclosure_payload_summary,
    checked_disclosure_payload_summary, compute_disclosure_content_sha256,
    validate_and_mark_reusable_envelopes,
};
pub use fx::{
    DEFAULT_FRED_FX_OBSERVATIONS_PATH, DEFAULT_SYNTHETIC_FX_AS_OF, FRED_FX_SERIES,
    FredFxQuoteConvention, FredFxRateProvider, FredFxSeriesSpec, FredSeriesFetcher, FxError,
    FxQuote, FxRateProvider, InMemoryFredFixtureFetcher, SUPPORTED_FX_CURRENCIES,
    StaticSyntheticFxProvider, fred_fx_series_for_currency, is_supported_fx_currency,
    parse_fred_fx_observations_json,
};
pub use grounding::{
    AuthorizedNumericFact, ExtractedNumericToken, GroundingAuthority, GroundingDiscrepancy,
    GroundingError, GroundingReport, MAX_REPAIR_RETRIES, NUMERIC_MATCH_TOLERANCE, NumericUnit,
    VerifiedNumericClaim, extract_numeric_tokens, validate_dispatch_draft, validate_lede_draft,
};
pub use http_client::{
    BoundedHttpClient, BoundedHttpResponse, DEFAULT_CONNECT_TIMEOUT, DEFAULT_INITIAL_BACKOFF,
    DEFAULT_MAX_BACKOFF, DEFAULT_MAX_RESPONSE_BYTES, DEFAULT_MAX_RETRIES, DEFAULT_TOTAL_DEADLINE,
    HttpClientConfig, HttpConfigError, HttpTransportError, QueryParam, ReadOnlyMethod,
    ReadOnlyRequest, RequestHeader, canonicalize_sanitized_query, format_sanitized_query,
    sanitize_url_locator, validate_request_url,
};
pub use live_adapters::{
    LiveObservationAdaptersConfig, OptInLiveObservationSource, StoreDisclosureVerifier,
};
pub use live_policy::{
    DEFAULT_LOOPBACK_PROBE_TIMEOUT, is_loopback_host, live_opt_in_from_env, parse_live_opt_in,
    probe_loopback_endpoint, validate_loopback_endpoint,
};
pub use live_smoke::{
    DEFAULT_UNVERIFIED_LIVE_CAPABILITIES, LIVE_OPT_IN_ENV_VAR, LIVE_OPT_IN_REQUIRED_VALUE,
    LIVE_SMOKE_CAPABILITY, LIVE_SMOKE_CONTRACT_ID, LIVE_SMOKE_COST_LABEL, LIVE_SMOKE_DATA_SCOPE,
    LIVE_SMOKE_DESTINATION_NAME, LIVE_SMOKE_RECEIPT_KIND, LIVE_SMOKE_RECEIPT_SCHEMA_VERSION,
    LiveNightWireOptIn, LiveSmokeAuthorization, LiveSmokeAuthorizationField,
    LiveSmokeAuthorizationSummary, LiveSmokeCostAuthorization, LiveSmokeError,
    LiveSmokeEvidenceReceipt, LiveSmokeExecutionSummary, LiveSmokeGate, LiveSmokeGroundingSummary,
    LiveSmokeModelIdentity, LiveSmokeRedactionSummary, LiveSmokeRunConfig,
    ValidatedLiveSmokeAuthorization, build_smoke_observation_batch, canonical_json_sha256,
    run_live_night_wire_smoke, verify_receipt_redaction, write_receipt_atomic,
};
pub use optional_provider::{
    ALLOWED_VAULT_SCHEMES, DisabledOptionalProvider, LicenseClass, LicenseClassOption,
    MAX_ATTRIBUTION_TEXT_LEN, MAX_VAULT_REF_LEN, OptionalProviderAdapter, OptionalProviderCategory,
    OptionalProviderConfig, OptionalProviderError, OptionalProviderFuture, OptionalProviderPayload,
    OptionalProviderQuery, SourceLicensingMetadata, validate_optional_provider_activation,
    validate_optional_vault_ref,
};
pub use orchestrator::{
    AgentFailureDiagnostic, DEFAULT_LIVE_AGENT_TIMEOUT, DEFAULT_LIVE_AGENT_TOKEN_BUDGET,
    LiveAgentExecutionReceipt, LiveCostBoundary, LiveNightWireOrchestrator, LiveNightWireRequest,
    LiveNightWireResult, LiveOrchestratorConfig, LivePortfolioContext, OrchestrationError,
    PARALLEL_SPECIALISTS, detect_stripped_paid_api_env_names, sanitized_live_env_vars,
};
pub use portfolio_ingest::{
    IngestError, PortfolioImportedHolding, PortfolioIngestFormat, PortfolioIngestOptions,
    ValidatedPortfolioBook, ValidatedTargetMix, ValidationIssue, compute_book_digest_v2,
    ingest_portfolio_file, ingest_portfolio_file_with_fx, ingest_target_mix_file,
    parse_portfolio_csv, parse_portfolio_csv_with_fx, parse_portfolio_json,
    parse_portfolio_json_with_fx, parse_rfc4180_csv, parse_target_mix_csv, parse_target_mix_json,
    read_bounded_utf8_file,
};
pub use portfolio_store::{
    BindingAccessMode, ImportPortfolioRequest, LIVE_PORTFOLIO_OPERATION, LIVE_PORTFOLIO_ROOM_ID,
    LiveBookQueryState, LivePortfolioStore, LivePortfolioStoreError, PersistedPortfolioImport,
    PersistedPortfolioImportRecord, PortfolioImportOptions, PortfolioImportReceipt,
    PortfolioImportReceiptWithMeta, PortfolioServiceBinding, validate_vault_ref,
};
pub use prompts::{
    AuthorizedPortfolioPromptContext, DispatchDraft, LIVE_PROMPT_SCHEMA_VERSION, LedeDraft,
    MAX_LIVE_PROMPT_BYTES, PromptDraftError, VersionedPrompt, build_chief_prompt,
    build_repair_prompt, build_specialist_prompt, dispatch_draft_schema, lede_draft_schema,
    parse_dispatch_draft_from_contribution, parse_lede_draft_from_contribution,
};
pub use provider_health::{
    LiveOperatingMode, LiveOverallStatus, LiveProvidersStatus, MAX_DIAGNOSTIC_CODE_LEN,
    MAX_DIAGNOSTIC_SUMMARY_LEN, ProviderHealthError, ProviderHealthInput, ProviderHealthSummary,
    ProviderObservationSignal, build_live_providers_status, evaluate_live_providers,
    evaluate_provider_health,
};
pub use quota_store::{
    BLS_KEYLESS_DAILY_LIMIT, BLS_REGISTERED_DAILY_LIMIT, QuotaError, QuotaStatus, SqliteQuotaStore,
};
pub use rate_limit::{
    AcquireSlotError, CircuitBreakerError, CircuitState, DEFAULT_CIRCUIT_FAILURE_THRESHOLD,
    DEFAULT_CIRCUIT_OPEN_COOLDOWN, DEFAULT_HOST_MAX_RPS, DEFAULT_SEC_MAX_RPS, EgressRateLimiter,
    HARD_CAP_SEC_MAX_RPS, HostEgressTelemetry, MAX_RETRY_AFTER_CAP, MAX_SEC_USER_AGENT_LEN,
    RateLimitConfig, RateLimitConfigError, SEC_USER_AGENT_ENV_VAR, SecUserAgent,
    compute_jittered_backoff, domain_family_for_host, effective_retry_delay, is_sec_gov_host,
    normalize_host_key, parse_retry_after,
};
pub use revocation::{
    PersistedPolicyVersionFloor, PersistedRevocationSnapshot, PersistedRevokedBinding,
    PersistedRevokedPrincipal, RevocationStoreError, SqliteRevocationStore,
};
pub use watchlist_ingest::{
    ValidatedWatchlist, WatchlistEntry, WatchlistPriority, ingest_watchlist_file,
    parse_watchlist_csv, parse_watchlist_json,
};
