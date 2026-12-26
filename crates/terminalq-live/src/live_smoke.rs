//! Opt-in live Night Wire smoke gate, runner, and SHA-256-bound redacted
//! promotion evidence receipt generator (PRD R014 / D008).
//!
//! Guarantees:
//! - **Default-deny:** [`LiveSmokeGate::default()`] is disabled. Executing the
//!   smoke requires BOTH `TERMINALQ_LIVE_OPT_IN=1` AND all four explicit
//!   authorization dimensions (`capability = "live-night-wire"`, concrete
//!   `127.0.0.1` loopback `local-anvil` destination, `data_scope = "local-test-book"`,
//!   and `cost = NoPaidSpend`). Any missing or invalid dimension refuses
//!   fail-closed before any file read, adapter construction, or socket open.
//! - **Zero paid spend & ambient key isolation:** Ambient `*_API_KEY`
//!   environment variables are ignored/stripped and never authorize external
//!   providers or paid spend (`paid_spend_microunits == 0`).
//! - **Full two-turn live Night Wire exercise:** Ingests the bounded local test
//!   book via symlink-safe [`read_bounded_utf8_file`] + [`parse_portfolio_json`],
//!   executes Turn 1 (5-agent `MARA`/`VIGIL`/`QUILL`/`LEDGER` -> `ATLAS`
//!   synthesis under initial mandate) and Turn 2 (mandate re-briefing reusing
//!   fresh cached envelopes while preserving Turn 1 verbatim), and enforces
//!   100% grounding verification and `OwnerOnly` private portfolio visibility.
//! - **SHA-256-bound redacted promotion receipt:** Records build, contract, and
//!   book SHA-256 digests, observed local model identity, grounding coverage,
//!   latency, `paid_spend_microunits: 0`, and explicit `unverified_capabilities`
//!   while scrubbing and fail-closed auditing against raw holdings, prompt
//!   bodies, host paths, and credential markers.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terminalq_domain::bot_run::{ExecutionGeneration, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::policy::contains_sensitive_marker;
use terminalq_domain::room::RoomId;
use terminalq_finance::{
    AssetClass, Coverage, EvidenceSourceKind, Horizon, MandateConfig, RiskBand,
};
use terminalq_runtime::revocation_bus::{
    AccountRef, DisclosureAudienceScope, RevocationBus as RuntimeRevocationBus,
    ServiceBindingRegistration,
};
use thiserror::Error;

use crate::DEFAULT_MAX_PAYLOAD_BYTES;
use crate::adapters::{
    ConsensusEstimate, EvidenceCacheStatus, EvidenceEnvelope, EvidenceFreshnessStatus,
    FredObservation, FredSeriesPayload, LiveProviderKind, MarketQuote, OhlcvBar, OhlcvSeries,
    SecFilingMetadata, SecFilingsPayload, SecFormType,
};
use crate::conflict_ledger::{ConflictLedgerConfig, LiveObservationBatch};
use crate::disclosure::{
    DenyAllDisclosureVerifier, DisclosureBarrier, LiveBriefingHistory, LiveBriefingStatus,
    PublicationVisibility,
};
use crate::grounding::MAX_REPAIR_RETRIES;
use crate::orchestrator::{
    DEFAULT_LIVE_AGENT_TIMEOUT, LiveCostBoundary, LiveNightWireOrchestrator, LiveNightWireRequest,
    LiveNightWireResult, LiveOrchestratorConfig, LivePortfolioContext, OrchestrationError,
    detect_stripped_paid_api_env_names,
};
use crate::portfolio_ingest::{
    IngestError, PortfolioIngestFormat, PortfolioIngestOptions, ValidatedPortfolioBook, hex_lower,
    parse_portfolio_csv, parse_portfolio_json, read_bounded_utf8_file,
};
use crate::prompts::{LIVE_PROMPT_SCHEMA_VERSION, dispatch_draft_schema, lede_draft_schema};

/// Environment variable that must be set to exact `"1"` to enable live Night
/// Wire smoke execution.
pub const LIVE_OPT_IN_ENV_VAR: &str = "TERMINALQ_LIVE_OPT_IN";

/// Exact opt-in environment value required to unlock [`LiveSmokeGate`].
pub const LIVE_OPT_IN_REQUIRED_VALUE: &str = "1";

/// Required authorization capability for the live Night Wire smoke.
pub const LIVE_SMOKE_CAPABILITY: &str = "live-night-wire";

/// Reviewable name of the authorized loopback local Anvil router destination.
pub const LIVE_SMOKE_DESTINATION_NAME: &str = "local-anvil";

/// Required authorization data scope for the live Night Wire smoke.
pub const LIVE_SMOKE_DATA_SCOPE: &str = "local-test-book";

/// Canonical CLI/receipt cost label for zero paid spend.
pub const LIVE_SMOKE_COST_LABEL: &str = "no-paid-spend";

/// Current schema version of [`LiveSmokeEvidenceReceipt`].
pub const LIVE_SMOKE_RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Receipt kind discriminator embedded in [`LiveSmokeEvidenceReceipt`].
pub const LIVE_SMOKE_RECEIPT_KIND: &str = "terminalq.live_night_wire_smoke.v1";

/// Stable contract identifier hashed into `contract_sha256`.
pub const LIVE_SMOKE_CONTRACT_ID: &str = "terminalq-live-night-wire-smoke.v1";

/// Maximum contract file size accepted when `--contract-file` is supplied (4 MiB).
pub const MAX_SMOKE_CONTRACT_FILE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum length permitted for `build_id`, `model_id`, and capability IDs.
const MAX_SAFE_IDENTIFIER_LEN: usize = 128;

/// Maximum permitted diagnostic message length emitted by smoke errors.
const MAX_SMOKE_DIAGNOSTIC_LEN: usize = 256;

/// Live capabilities NOT exercised by the loopback local-test-book Night Wire
/// smoke; these MUST always remain explicitly listed in `unverified_capabilities`.
pub const DEFAULT_UNVERIFIED_LIVE_CAPABILITIES: &[&str] = &[
    "hosted-model",
    "live-fred-macro-api",
    "live-market-quotes-api",
    "live-sec-edgar-api",
    "personal-portfolio-book",
    "room-disclosure-publish",
];

/// Fixed synthetic demo book total (`$121,890.05`) guarded against reuse in
/// live smoke books.
const SYNTHETIC_DEMO_TOTAL_CENTS: i64 = 12_189_005;

/// Credential-shaped substrings forbidden inside any emitted receipt or
/// diagnostic string.
const FORBIDDEN_RECEIPT_SECRET_SUBSTRINGS: &[&str] = &[
    "-----begin ",
    "authorization:",
    "bearer ",
    "ghp_",
    "gho_",
    "github_pat_",
    "sk-proj-",
    "sk-ant-",
    "sk-live-",
    "sk-or-",
    "xoxb-",
    "xoxp-",
    "aiza",
    "password=",
    "api_key=",
    "apikey=",
    "access_token=",
    "client_secret=",
    "token=",
    "vault_ref",
];

/// Host-local path or private network markers forbidden in public-safe receipts.
const FORBIDDEN_RECEIPT_HOST_MARKERS: &[&str] = &[
    "/home/",
    "/users/",
    "c:\\",
    "c:\\users\\",
    ".ts.net",
    "100.64.",
];

const SMOKE_OWNER_ID: &str = "usr_live_smoke_owner";
const SMOKE_ROOM_ID: &str = "rm_live_night_wire_smoke";
const SMOKE_BINDING_ID: &str = "bnd_live_smoke_test_book";
const SMOKE_ACCOUNT_REF: &str = "acct_live_smoke_test_book";
const SMOKE_PORTFOLIO_EVIDENCE_ID: &str = "ev_live_smoke_test_book";

const SMOKE_INITIAL_PROMPT: &str =
    "Run initial Night Wire live smoke briefing for the isolated local test book.";
const SMOKE_REBRIEF_PROMPT: &str =
    "Re-brief Night Wire under the updated mandate while reusing fresh cached observations.";

static RECEIPT_STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Explicit opt-in state parsed strictly from `TERMINALQ_LIVE_OPT_IN=1`.
///
/// Defaults to disabled (default-deny).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveNightWireOptIn {
    enabled: bool,
}

impl LiveNightWireOptIn {
    /// Enables opt-in ONLY when `value == Some("1")`.
    pub fn from_env_value(value: Option<&str>) -> Self {
        Self {
            enabled: value == Some(LIVE_OPT_IN_REQUIRED_VALUE),
        }
    }

    /// Reads ONLY [`LIVE_OPT_IN_ENV_VAR`] from the process environment.
    /// Ambient `*_API_KEY` variables are never inspected for opt-in.
    pub fn from_process_env() -> Self {
        let raw = std::env::var(LIVE_OPT_IN_ENV_VAR).ok();
        Self::from_env_value(raw.as_deref())
    }

    /// Returns `true` iff `TERMINALQ_LIVE_OPT_IN=1` was explicitly supplied.
    pub const fn is_enabled(self) -> bool {
        self.enabled
    }
}

/// Explicit cost authorization attached to a live Night Wire smoke invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveSmokeCostAuthorization {
    /// Zero paid spend (`paid_spend_microunits == 0`). Required by policy.
    NoPaidSpend,
    /// Any paid spend budget. Always refused fail-closed by [`LiveSmokeGate`].
    PaidSpend { maximum_microunits: u64 },
}

/// One of the four required authorization dimensions for the live Night Wire smoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiveSmokeAuthorizationField {
    Capability,
    Destination,
    DataScope,
    Cost,
}

impl fmt::Display for LiveSmokeAuthorizationField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Capability => "capability",
            Self::Destination => "destination",
            Self::DataScope => "data_scope",
            Self::Cost => "cost",
        };
        f.write_str(label)
    }
}

/// Four-dimensional explicit authorization record. All fields default to absent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveSmokeAuthorization {
    capability: Option<String>,
    destination_name: Option<String>,
    destination_addr: Option<SocketAddr>,
    data_scope: Option<String>,
    cost: Option<LiveSmokeCostAuthorization>,
}

impl LiveSmokeAuthorization {
    /// Authorizes the requested capability (policy accepts only `"live-night-wire"`).
    pub fn authorize_capability(mut self, capability: impl Into<String>) -> Self {
        self.capability = Some(capability.into());
        self
    }

    /// Authorizes the named destination and concrete socket address (policy
    /// accepts only `"local-anvil"` on IPv4 `127.0.0.1` with non-zero port).
    pub fn authorize_destination(
        mut self,
        destination_name: impl Into<String>,
        destination_addr: SocketAddr,
    ) -> Self {
        self.destination_name = Some(destination_name.into());
        self.destination_addr = Some(destination_addr);
        self
    }

    /// Authorizes the data scope (policy accepts only `"local-test-book"`).
    pub fn authorize_data_scope(mut self, data_scope: impl Into<String>) -> Self {
        self.data_scope = Some(data_scope.into());
        self
    }

    /// Authorizes the cost boundary (policy accepts only [`LiveSmokeCostAuthorization::NoPaidSpend`]).
    pub fn authorize_cost(mut self, cost: LiveSmokeCostAuthorization) -> Self {
        self.cost = Some(cost);
        self
    }
}

/// Validated, immutable authorization guaranteed to satisfy all D008/R014 rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedLiveSmokeAuthorization {
    capability: String,
    destination_name: String,
    destination_addr: SocketAddr,
    data_scope: String,
    cost: LiveSmokeCostAuthorization,
}

impl ValidatedLiveSmokeAuthorization {
    pub fn capability(&self) -> &str {
        &self.capability
    }

    pub fn destination_name(&self) -> &str {
        &self.destination_name
    }

    pub const fn destination_addr(&self) -> SocketAddr {
        self.destination_addr
    }

    /// Canonical HTTP loopback URL (`http://127.0.0.1:<port>`).
    pub fn endpoint_url(&self) -> String {
        format!("http://{}", self.destination_addr)
    }

    pub fn data_scope(&self) -> &str {
        &self.data_scope
    }

    pub const fn cost(&self) -> LiveSmokeCostAuthorization {
        self.cost
    }
}

/// Fail-closed default-deny gate enforcing `TERMINALQ_LIVE_OPT_IN=1` and all
/// four authorization dimensions before any file read or socket open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveSmokeGate {
    opt_in: LiveNightWireOptIn,
}

impl LiveSmokeGate {
    /// Creates a gate from an explicit [`LiveNightWireOptIn`].
    pub const fn from_opt_in(opt_in: LiveNightWireOptIn) -> Self {
        Self { opt_in }
    }

    /// Creates a gate from an optional `TERMINALQ_LIVE_OPT_IN` string value.
    pub fn from_env_value(value: Option<&str>) -> Self {
        Self::from_opt_in(LiveNightWireOptIn::from_env_value(value))
    }

    /// Creates a gate reading only `TERMINALQ_LIVE_OPT_IN` from process env.
    pub fn from_process_env() -> Self {
        Self::from_opt_in(LiveNightWireOptIn::from_process_env())
    }

    /// Validates opt-in and every authorization dimension fail-closed.
    pub fn validate(
        &self,
        authorization: &LiveSmokeAuthorization,
    ) -> Result<ValidatedLiveSmokeAuthorization, LiveSmokeError> {
        if !self.opt_in.is_enabled() {
            return Err(LiveSmokeError::NotOptedIn);
        }

        let capability =
            authorization
                .capability
                .as_deref()
                .ok_or(LiveSmokeError::MissingAuthorization(
                    LiveSmokeAuthorizationField::Capability,
                ))?;
        let destination_name = authorization.destination_name.as_deref().ok_or(
            LiveSmokeError::MissingAuthorization(LiveSmokeAuthorizationField::Destination),
        )?;
        let destination_addr =
            authorization
                .destination_addr
                .ok_or(LiveSmokeError::MissingAuthorization(
                    LiveSmokeAuthorizationField::Destination,
                ))?;
        let data_scope =
            authorization
                .data_scope
                .as_deref()
                .ok_or(LiveSmokeError::MissingAuthorization(
                    LiveSmokeAuthorizationField::DataScope,
                ))?;
        let cost = authorization
            .cost
            .ok_or(LiveSmokeError::MissingAuthorization(
                LiveSmokeAuthorizationField::Cost,
            ))?;

        if capability != LIVE_SMOKE_CAPABILITY {
            return Err(LiveSmokeError::PolicyViolation {
                reason: "capability must be exactly live-night-wire".to_string(),
            });
        }
        if destination_name != LIVE_SMOKE_DESTINATION_NAME {
            return Err(LiveSmokeError::PolicyViolation {
                reason: "destination name must be exactly local-anvil".to_string(),
            });
        }
        if destination_addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) || destination_addr.port() == 0
        {
            return Err(LiveSmokeError::PolicyViolation {
                reason:
                    "destination must be a concrete 127.0.0.1 loopback socket with non-zero port"
                        .to_string(),
            });
        }
        if data_scope != LIVE_SMOKE_DATA_SCOPE {
            return Err(LiveSmokeError::PolicyViolation {
                reason: "data_scope must be exactly local-test-book".to_string(),
            });
        }
        if cost != LiveSmokeCostAuthorization::NoPaidSpend {
            return Err(LiveSmokeError::PolicyViolation {
                reason: "cost authorization must be no-paid-spend".to_string(),
            });
        }

        Ok(ValidatedLiveSmokeAuthorization {
            capability: capability.to_string(),
            destination_name: destination_name.to_string(),
            destination_addr,
            data_scope: data_scope.to_string(),
            cost,
        })
    }
}

/// Complete configuration for executing [`run_live_night_wire_smoke`].
#[derive(Clone)]
pub struct LiveSmokeRunConfig {
    pub authorization: LiveSmokeAuthorization,
    pub book_path: PathBuf,
    pub allowed_book_root: Option<PathBuf>,
    pub model_id: String,
    pub build_id: String,
    pub contract_path: Option<PathBuf>,
    pub initial_mandate: MandateConfig,
    pub rebrief_mandate: MandateConfig,
    pub per_agent_timeout: Duration,
    pub max_repair_retries: u8,
    pub reference_now: DateTime<Utc>,
    pub local_router_auth_header: Option<String>,
    pub extra_unverified_capabilities: Vec<String>,
    pub receipt_output_path: Option<PathBuf>,
    /// Optional explicit snapshot of ambient environment variable names (names
    /// ONLY, never values). When `None`, scans `std::env::vars_os()` keys only.
    pub ambient_env_names_override: Option<Vec<String>>,
}

impl fmt::Debug for LiveSmokeRunConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveSmokeRunConfig")
            .field("authorization", &self.authorization)
            .field("book_path", &self.book_path)
            .field("allowed_book_root", &self.allowed_book_root)
            .field("model_id", &self.model_id)
            .field("build_id", &self.build_id)
            .field("contract_path", &self.contract_path)
            .field("initial_mandate", &self.initial_mandate)
            .field("rebrief_mandate", &self.rebrief_mandate)
            .field("per_agent_timeout", &self.per_agent_timeout)
            .field("max_repair_retries", &self.max_repair_retries)
            .field("reference_now", &self.reference_now)
            .field(
                "local_router_auth_header",
                &self.local_router_auth_header.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "extra_unverified_capabilities",
                &self.extra_unverified_capabilities,
            )
            .field("receipt_output_path", &self.receipt_output_path)
            .finish()
    }
}

impl LiveSmokeRunConfig {
    /// Creates a default-configured smoke run targeting `book_path` and `model_id`
    /// with Balanced -> Active mandate re-briefing.
    pub fn new(
        authorization: LiveSmokeAuthorization,
        book_path: impl Into<PathBuf>,
        model_id: impl Into<String>,
    ) -> Self {
        Self {
            authorization,
            book_path: book_path.into(),
            allowed_book_root: None,
            model_id: model_id.into(),
            build_id: format!("{}-{}", crate::CRATE_NAME, env!("CARGO_PKG_VERSION")),
            contract_path: None,
            initial_mandate: MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us),
            rebrief_mandate: MandateConfig::new(RiskBand::Active, Horizon::TenYear, Coverage::Us),
            per_agent_timeout: DEFAULT_LIVE_AGENT_TIMEOUT,
            max_repair_retries: MAX_REPAIR_RETRIES,
            reference_now: DateTime::<Utc>::from(std::time::SystemTime::now()),
            local_router_auth_header: None,
            extra_unverified_capabilities: Vec::new(),
            receipt_output_path: None,
            ambient_env_names_override: None,
        }
    }

    pub fn with_build_id(mut self, build_id: impl Into<String>) -> Self {
        self.build_id = build_id.into();
        self
    }

    pub fn with_contract_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.contract_path = Some(path.into());
        self
    }

    pub fn with_allowed_book_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.allowed_book_root = Some(root.into());
        self
    }

    pub fn with_mandates(
        mut self,
        initial_mandate: MandateConfig,
        rebrief_mandate: MandateConfig,
    ) -> Self {
        self.initial_mandate = initial_mandate;
        self.rebrief_mandate = rebrief_mandate;
        self
    }

    pub fn with_per_agent_timeout(mut self, timeout: Duration) -> Self {
        self.per_agent_timeout = timeout;
        self
    }

    pub fn with_reference_now(mut self, now: DateTime<Utc>) -> Self {
        self.reference_now = now;
        self
    }

    pub fn with_receipt_output_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.receipt_output_path = Some(path.into());
        self
    }

    pub fn with_extra_unverified_capabilities(
        mut self,
        capabilities: impl IntoIterator<Item = String>,
    ) -> Self {
        self.extra_unverified_capabilities = capabilities.into_iter().collect();
        self
    }

    pub fn with_local_router_auth_header(mut self, header: impl Into<String>) -> Self {
        self.local_router_auth_header = Some(header.into());
        self
    }

    pub fn with_ambient_env_names_override(
        mut self,
        names: impl IntoIterator<Item = String>,
    ) -> Self {
        self.ambient_env_names_override = Some(names.into_iter().collect());
        self
    }
}

/// Redacted authorization summary embedded in [`LiveSmokeEvidenceReceipt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSmokeAuthorizationSummary {
    pub opt_in_env: String,
    pub capability: String,
    pub destination_name: String,
    pub destination_addr: String,
    pub data_scope: String,
    pub cost_boundary: String,
}

/// Observed local model identity recorded in [`LiveSmokeEvidenceReceipt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSmokeModelIdentity {
    pub requested_model: String,
    pub observed_actual_models: Vec<String>,
}

/// Grounding coverage metrics aggregated across initial synthesis and mandate
/// re-briefing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSmokeGroundingSummary {
    pub all_agents_grounded: bool,
    pub grounded_agents_count: usize,
    pub expected_agents_count: usize,
    pub grounding_coverage_pct: f64,
    pub verified_citations_count: usize,
    pub verified_numeric_claims_count: usize,
    pub discrepancies_count: usize,
}

/// Redacted execution telemetry for the two-turn live Night Wire smoke.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSmokeExecutionSummary {
    pub prompt_schema_version: String,
    pub initial_mandate_risk_band: String,
    pub rebrief_mandate_risk_band: String,
    pub briefing_versions_recorded: usize,
    pub prior_version_preserved: bool,
    pub reused_cached_evidence_count: usize,
    pub initial_visibility: String,
    pub rebrief_visibility: String,
    pub room_published: bool,
    pub agents_executed: usize,
    pub repair_retries_used: usize,
    pub total_tokens_used: u64,
    pub initial_latency_ms: u64,
    pub rebrief_latency_ms: u64,
    pub total_latency_ms: u64,
    pub completed_at: DateTime<Utc>,
}

/// Explicit redaction attestation recorded in [`LiveSmokeEvidenceReceipt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSmokeRedactionSummary {
    pub raw_holdings_scrubbed: bool,
    pub prompt_bodies_scrubbed: bool,
    pub credential_markers_scrubbed: bool,
    pub scrubbed_categories: Vec<String>,
}

/// SHA-256-bound redacted promotion evidence receipt emitted by a successful
/// opt-in live Night Wire smoke (PRD R014 / D008).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSmokeEvidenceReceipt {
    pub schema_version: u32,
    pub receipt_kind: String,
    pub status: String,
    pub build_id: String,
    pub build_sha256: String,
    pub contract_id: String,
    pub contract_sha256: String,
    pub book_sha256: String,
    pub book_canonical_sha256: String,
    pub book_holdings_count: usize,
    pub authorization: LiveSmokeAuthorizationSummary,
    pub model_identity: LiveSmokeModelIdentity,
    pub execution: LiveSmokeExecutionSummary,
    pub grounding: LiveSmokeGroundingSummary,
    pub paid_spend_microunits: u64,
    pub stripped_paid_api_env_var_count: usize,
    pub verified_capabilities: Vec<String>,
    pub unverified_capabilities: Vec<String>,
    pub redaction: LiveSmokeRedactionSummary,
    pub receipt_sha256: String,
}

impl LiveSmokeEvidenceReceipt {
    /// Computes the deterministic SHA-256 digest over the canonical JSON
    /// encoding of every receipt field except `receipt_sha256`.
    pub fn compute_receipt_sha256(&self) -> Result<String, LiveSmokeError> {
        let mut value = serde_json::to_value(self).map_err(|err| LiveSmokeError::Internal {
            reason: sanitize_smoke_diagnostic(&err.to_string()),
        })?;
        let obj = value
            .as_object_mut()
            .ok_or_else(|| LiveSmokeError::Internal {
                reason: "receipt did not serialize to a JSON object".to_string(),
            })?;
        obj.remove("receipt_sha256");
        Ok(canonical_json_sha256(&value))
    }

    /// Verifies receipt schema invariants, zero-spend invariant, grounding
    /// completeness, unverified capability coverage, and `receipt_sha256`.
    pub fn verify_integrity(&self) -> Result<(), LiveSmokeError> {
        if self.schema_version != LIVE_SMOKE_RECEIPT_SCHEMA_VERSION {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: format!("unsupported receipt schema_version {}", self.schema_version),
            });
        }
        if self.receipt_kind != LIVE_SMOKE_RECEIPT_KIND {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "unexpected receipt_kind".to_string(),
            });
        }
        if self.status != "verified" {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "receipt status must be verified".to_string(),
            });
        }
        if self.paid_spend_microunits != 0 {
            return Err(LiveSmokeError::PaidSpendObserved {
                microunits: self.paid_spend_microunits,
            });
        }
        if self.authorization.opt_in_env != LIVE_OPT_IN_ENV_VAR
            || self.authorization.capability != LIVE_SMOKE_CAPABILITY
            || self.authorization.destination_name != LIVE_SMOKE_DESTINATION_NAME
            || self.authorization.data_scope != LIVE_SMOKE_DATA_SCOPE
            || self.authorization.cost_boundary != LIVE_SMOKE_COST_LABEL
        {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "receipt authorization summary violates live smoke policy".to_string(),
            });
        }
        if self.verified_capabilities != [LIVE_SMOKE_CAPABILITY] {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "verified_capabilities must contain only live-night-wire".to_string(),
            });
        }
        for required_unverified in DEFAULT_UNVERIFIED_LIVE_CAPABILITIES {
            if !self
                .unverified_capabilities
                .iter()
                .any(|cap| cap == required_unverified)
            {
                return Err(LiveSmokeError::IntegrityViolation {
                    reason: format!(
                        "unverified_capabilities omits required unexercised capability {required_unverified}"
                    ),
                });
            }
        }
        if self
            .unverified_capabilities
            .iter()
            .any(|cap| cap == LIVE_SMOKE_CAPABILITY)
        {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "verified capability cannot also appear in unverified_capabilities"
                    .to_string(),
            });
        }
        if self.model_identity.observed_actual_models.is_empty() {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "observed_actual_models must not be empty".to_string(),
            });
        }
        if !self.grounding.all_agents_grounded
            || self.grounding.grounded_agents_count != self.grounding.expected_agents_count
            || self.grounding.expected_agents_count != 10
            || self.grounding.discrepancies_count != 0
        {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "receipt grounding summary does not attest 10/10 grounded agents"
                    .to_string(),
            });
        }
        if self.execution.briefing_versions_recorded != 2
            || !self.execution.prior_version_preserved
            || self.execution.room_published
            || self.execution.initial_visibility != "owner_only"
            || self.execution.rebrief_visibility != "owner_only"
        {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "receipt execution summary violates two-turn owner-only invariants"
                    .to_string(),
            });
        }
        if !self.redaction.raw_holdings_scrubbed
            || !self.redaction.prompt_bodies_scrubbed
            || !self.redaction.credential_markers_scrubbed
        {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "receipt redaction attestations must all be true".to_string(),
            });
        }
        for (name, digest) in [
            ("build_sha256", self.build_sha256.as_str()),
            ("contract_sha256", self.contract_sha256.as_str()),
            ("book_sha256", self.book_sha256.as_str()),
            ("book_canonical_sha256", self.book_canonical_sha256.as_str()),
            ("receipt_sha256", self.receipt_sha256.as_str()),
        ] {
            if !is_64_lowercase_hex(digest) {
                return Err(LiveSmokeError::IntegrityViolation {
                    reason: format!("{name} must be a 64-character lowercase hex SHA-256 digest"),
                });
            }
        }
        let expected = self.compute_receipt_sha256()?;
        if expected != self.receipt_sha256 {
            return Err(LiveSmokeError::IntegrityViolation {
                reason: "receipt_sha256 mismatch".to_string(),
            });
        }
        Ok(())
    }

    /// Serializes the receipt as pretty-printed JSON after verifying integrity.
    pub fn to_pretty_json(&self) -> Result<String, LiveSmokeError> {
        self.verify_integrity()?;
        serde_json::to_string_pretty(self).map_err(|err| LiveSmokeError::Internal {
            reason: sanitize_smoke_diagnostic(&err.to_string()),
        })
    }
}

/// Fail-closed errors returned by [`LiveSmokeGate`] and [`run_live_night_wire_smoke`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LiveSmokeError {
    #[error("live Night Wire smoke refused: TERMINALQ_LIVE_OPT_IN=1 is required")]
    NotOptedIn,

    #[error("live Night Wire smoke refused: missing explicit {0} authorization")]
    MissingAuthorization(LiveSmokeAuthorizationField),

    #[error("live Night Wire smoke policy refused: {reason}")]
    PolicyViolation { reason: String },

    #[error("invalid live Night Wire smoke configuration: {reason}")]
    InvalidConfig { reason: String },

    #[error("local test book ingestion failed: {reason}")]
    BookIngestionFailed { reason: String },

    #[error("live Night Wire orchestration failed: {reason}")]
    OrchestrationFailed { reason: String },

    #[error("live Night Wire smoke invariant failed: {reason}")]
    InvariantFailed { reason: String },

    #[error("live Night Wire smoke observed forbidden paid spend: {microunits} microunits")]
    PaidSpendObserved { microunits: u64 },

    #[error("live Night Wire receipt redaction check failed: {reason}")]
    RedactionViolation { reason: String },

    #[error("live Night Wire receipt integrity verification failed: {reason}")]
    IntegrityViolation { reason: String },

    #[error("live Night Wire receipt I/O failed: {reason}")]
    ReceiptIo { reason: String },

    #[error("live Night Wire smoke internal error: {reason}")]
    Internal { reason: String },
}

/// Executes the full opt-in live Night Wire smoke:
/// 1. Validates `TERMINALQ_LIVE_OPT_IN=1` and all four authorization dimensions
///    before any file read, adapter construction, or socket open.
/// 2. Ingests the bounded local test book with symlink protection and computes
///    its SHA-256 digest.
/// 3. Runs Turn 1 (5-agent Night Wire synthesis) and Turn 2 (mandate re-briefing
///    reusing fresh cached envelopes while preserving Turn 1 verbatim) against
///    the authorized loopback `127.0.0.1` local Anvil router with `NoPaidSpend`.
/// 4. Verifies 100% grounding, `OwnerOnly` visibility, and `paid_spend_microunits == 0`.
/// 5. Builds, redaction-audits, integrity-binds (`receipt_sha256`), and
///    optionally writes the redacted promotion evidence receipt atomically.
pub async fn run_live_night_wire_smoke(
    gate: &LiveSmokeGate,
    config: &LiveSmokeRunConfig,
) -> Result<LiveSmokeEvidenceReceipt, LiveSmokeError> {
    // 1. Fail-closed default-deny gate BEFORE any file I/O or network activity.
    let validated_auth = gate.validate(&config.authorization)?;
    validate_run_config(config)?;

    // Audit stripped ambient paid-API env var names (never reading values).
    let ambient_names: Vec<String> = match &config.ambient_env_names_override {
        Some(names) => names.clone(),
        None => std::env::vars_os()
            .filter_map(|(k, _)| k.into_string().ok())
            .collect(),
    };
    let stripped_paid_api_env_vars =
        detect_stripped_paid_api_env_names(ambient_names.iter().map(String::as_str));

    // Compute build and contract SHA-256 digests before opening any socket.
    let build_sha256 = compute_build_sha256(&config.build_id);
    let contract_sha256 = compute_contract_sha256(config.contract_path.as_deref())?;

    // 2. Bounded symlink-safe ingestion of the local test book (single atomic read
    //    so parsed content and `book_sha256` bind the exact same bytes).
    let (book, book_sha256) = ingest_smoke_book(config)?;

    // Build deterministic fresh reference observations for the local test book
    // without contacting any external market/macro/SEC providers.
    let observations = build_smoke_observation_batch(&book, config.reference_now);

    // 3. Wire LocalAnvilAdapter over authorized loopback 127.0.0.1 with strict
    //    NoPaidSpend and DenyAllDisclosureVerifier (OwnerOnly privacy barrier).
    let runtime_bus = RuntimeRevocationBus::new();
    let owner_id = PrincipalId::parse(SMOKE_OWNER_ID).map_err(|err| LiveSmokeError::Internal {
        reason: sanitize_smoke_diagnostic(&err.to_string()),
    })?;
    let owner_principal = Principal::new(owner_id.clone(), PrincipalKind::Human, "Smoke Owner")
        .map_err(|err| LiveSmokeError::Internal {
            reason: sanitize_smoke_diagnostic(&err.to_string()),
        })?;
    let account_ref =
        AccountRef::parse(SMOKE_ACCOUNT_REF).map_err(|err| LiveSmokeError::Internal {
            reason: sanitize_smoke_diagnostic(&err.to_string()),
        })?;
    runtime_bus
        .register_service_binding(ServiceBindingRegistration {
            binding_id: SMOKE_BINDING_ID.to_string(),
            owner_principal_id: owner_id,
            account_ref: account_ref.clone(),
            policy_version: 1,
        })
        .map_err(|err| LiveSmokeError::Internal {
            reason: sanitize_smoke_diagnostic(&err.to_string()),
        })?;

    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&runtime_bus),
        Arc::new(DenyAllDisclosureVerifier),
    ));

    let mut orch_cfg =
        LiveOrchestratorConfig::loopback(validated_auth.endpoint_url(), &config.model_id)
            .with_per_agent_timeout(config.per_agent_timeout)
            .with_max_repair_retries(config.max_repair_retries);
    orch_cfg.cost_boundary = LiveCostBoundary::NoPaidSpend;
    if let Some(auth_header) = &config.local_router_auth_header {
        orch_cfg = orch_cfg.with_local_router_auth_header(auth_header.clone());
    }

    let orchestrator =
        LiveNightWireOrchestrator::new(orch_cfg, barrier).map_err(map_orchestration_error)?;

    let room_id = RoomId::parse(SMOKE_ROOM_ID).map_err(|err| LiveSmokeError::Internal {
        reason: sanitize_smoke_diagnostic(&err.to_string()),
    })?;
    let mut history = LiveBriefingHistory::new(&room_id);

    let portfolio_ctx = LivePortfolioContext {
        book: book.clone(),
        service_binding_id: SMOKE_BINDING_ID.to_string(),
        account_ref: Some(account_ref),
        grant_id: None,
        portfolio_evidence_id: SMOKE_PORTFOLIO_EVIDENCE_ID.to_string(),
    };

    let enqueued_epoch = 1;

    let overall_start = Instant::now();

    // Turn 1: Initial 5-agent live Night Wire synthesis under `initial_mandate`.
    let turn1_req = LiveNightWireRequest {
        room_id: room_id.clone(),
        owner_principal: owner_principal.clone(),
        turn_id: TurnId::parse("turn_live_smoke_01").map_err(|err| LiveSmokeError::Internal {
            reason: sanitize_smoke_diagnostic(&err.to_string()),
        })?,
        execution_generation: ExecutionGeneration::new(1).map_err(|err| {
            LiveSmokeError::Internal {
                reason: sanitize_smoke_diagnostic(&err.to_string()),
            }
        })?,
        user_prompt: SMOKE_INITIAL_PROMPT.to_string(),
        mandate: config.initial_mandate,
        policy_version: 1,
        enqueued_epoch,
        now: config.reference_now,
        observations: observations.clone(),
        conflict_ledger_config: ConflictLedgerConfig::default(),
        portfolio_context: Some(portfolio_ctx.clone()),
        target_audience: DisclosureAudienceScope::RoomMembers,
        disclosure_id: None,
        required_provider_kinds: vec![
            LiveProviderKind::LocalPortfolio,
            LiveProviderKind::MarketQuotes,
            LiveProviderKind::MacroFred,
            LiveProviderKind::SecEdgar,
        ],
    };

    let t1_start = Instant::now();
    let res_v1 = orchestrator
        .rebrief_for_mandate(&mut history, turn1_req, config.initial_mandate)
        .await
        .map_err(map_orchestration_error)?;
    let initial_latency_ms = duration_to_u64_ms(t1_start.elapsed());

    // Turn 2: Mandate re-briefing reusing fresh cached envelopes within TTL
    // while preserving Turn 1 verbatim in `LiveBriefingHistory`.
    let rebrief_now = config.reference_now + chrono::Duration::seconds(15);
    let turn2_req = LiveNightWireRequest {
        room_id,
        owner_principal,
        turn_id: TurnId::parse("turn_live_smoke_02").map_err(|err| LiveSmokeError::Internal {
            reason: sanitize_smoke_diagnostic(&err.to_string()),
        })?,
        execution_generation: ExecutionGeneration::new(2).map_err(|err| {
            LiveSmokeError::Internal {
                reason: sanitize_smoke_diagnostic(&err.to_string()),
            }
        })?,
        user_prompt: SMOKE_REBRIEF_PROMPT.to_string(),
        mandate: config.initial_mandate,
        policy_version: 1,
        enqueued_epoch,
        now: rebrief_now,
        observations,
        conflict_ledger_config: ConflictLedgerConfig::default(),
        portfolio_context: Some(portfolio_ctx),
        target_audience: DisclosureAudienceScope::RoomMembers,
        disclosure_id: None,
        required_provider_kinds: vec![
            LiveProviderKind::LocalPortfolio,
            LiveProviderKind::MarketQuotes,
            LiveProviderKind::MacroFred,
            LiveProviderKind::SecEdgar,
        ],
    };

    let t2_start = Instant::now();
    let res_v2 = orchestrator
        .rebrief_for_mandate(&mut history, turn2_req, config.rebrief_mandate)
        .await
        .map_err(map_orchestration_error)?;
    let rebrief_latency_ms = duration_to_u64_ms(t2_start.elapsed());
    let total_latency_ms = duration_to_u64_ms(overall_start.elapsed());

    // 4. Verify strict post-conditions across both turns.
    verify_two_turn_postconditions(&res_v1, &res_v2, &history)?;

    // Merge stripped paid-API env var names observed at both gate and orchestrator.
    let mut merged_stripped: BTreeSet<String> = stripped_paid_api_env_vars.into_iter().collect();
    merged_stripped.extend(res_v1.stripped_paid_api_env_vars.iter().cloned());
    merged_stripped.extend(res_v2.stripped_paid_api_env_vars.iter().cloned());

    // Collect actual observed local model IDs and validate safety/redaction.
    let mut observed_models = BTreeSet::new();
    let mut grounded_agents_count = 0usize;
    let mut verified_citations_count = 0usize;
    let mut verified_numeric_claims_count = 0usize;
    let mut discrepancies_count = 0usize;
    let mut repair_retries_used = 0usize;
    let mut total_tokens_used = 0u64;

    for receipt in res_v1
        .agent_receipts
        .iter()
        .chain(res_v2.agent_receipts.iter())
    {
        if !is_safe_model_identifier(&receipt.actual_model) {
            return Err(LiveSmokeError::RedactionViolation {
                reason: "observed actual_model contains unsafe or credential-shaped text"
                    .to_string(),
            });
        }
        observed_models.insert(receipt.actual_model.clone());
        if receipt.grounding_report.passed {
            grounded_agents_count += 1;
        }
        verified_citations_count += receipt.grounding_report.verified_citations.len();
        verified_numeric_claims_count += receipt.grounding_report.verified_numbers.len();
        discrepancies_count += receipt.grounding_report.discrepancies.len();
        if receipt.repair_retry_used {
            repair_retries_used += 1;
        }
        total_tokens_used = total_tokens_used.saturating_add(receipt.tokens_used);
    }

    let expected_agents_count = 10usize;
    let agents_executed = res_v1.agent_receipts.len() + res_v2.agent_receipts.len();
    if agents_executed != expected_agents_count
        || grounded_agents_count != expected_agents_count
        || discrepancies_count != 0
    {
        return Err(LiveSmokeError::InvariantFailed {
            reason: format!(
                "expected 10/10 grounded agent executions with 0 discrepancies, got {grounded_agents_count}/{agents_executed} with {discrepancies_count} discrepancies"
            ),
        });
    }

    let mut unverified_set: BTreeSet<String> = DEFAULT_UNVERIFIED_LIVE_CAPABILITIES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for cap in &config.extra_unverified_capabilities {
        unverified_set.insert(cap.clone());
    }

    let versions = history.all_versions();
    let prior_version_preserved = versions.len() == 2
        && versions[0].version == 1
        && versions[0].status == LiveBriefingStatus::Superseded
        && versions[0].briefing_id == res_v1.briefing_id
        && versions[1].version == 2
        && versions[1].status == LiveBriefingStatus::Current
        && versions[1].supersedes.as_deref() == Some(res_v1.briefing_id.as_str())
        && versions[1].briefing_id == res_v2.briefing_id;

    let mut evidence_receipt = LiveSmokeEvidenceReceipt {
        schema_version: LIVE_SMOKE_RECEIPT_SCHEMA_VERSION,
        receipt_kind: LIVE_SMOKE_RECEIPT_KIND.to_string(),
        status: "verified".to_string(),
        build_id: config.build_id.clone(),
        build_sha256,
        contract_id: LIVE_SMOKE_CONTRACT_ID.to_string(),
        contract_sha256,
        book_sha256,
        book_canonical_sha256: book.content_sha256.clone(),
        book_holdings_count: book.valued_portfolio.holdings.len(),
        authorization: LiveSmokeAuthorizationSummary {
            opt_in_env: LIVE_OPT_IN_ENV_VAR.to_string(),
            capability: validated_auth.capability().to_string(),
            destination_name: validated_auth.destination_name().to_string(),
            destination_addr: validated_auth.destination_addr().to_string(),
            data_scope: validated_auth.data_scope().to_string(),
            cost_boundary: LIVE_SMOKE_COST_LABEL.to_string(),
        },
        model_identity: LiveSmokeModelIdentity {
            requested_model: config.model_id.clone(),
            observed_actual_models: observed_models.into_iter().collect(),
        },
        execution: LiveSmokeExecutionSummary {
            prompt_schema_version: LIVE_PROMPT_SCHEMA_VERSION.to_string(),
            initial_mandate_risk_band: config.initial_mandate.risk_band.value().to_string(),
            rebrief_mandate_risk_band: config.rebrief_mandate.risk_band.value().to_string(),
            briefing_versions_recorded: versions.len(),
            prior_version_preserved,
            reused_cached_evidence_count: res_v2.reused_cached_evidence_ids.len(),
            initial_visibility: visibility_label(res_v1.visibility).to_string(),
            rebrief_visibility: visibility_label(res_v2.visibility).to_string(),
            room_published: res_v1.room_published || res_v2.room_published,
            agents_executed,
            repair_retries_used,
            total_tokens_used,
            initial_latency_ms,
            rebrief_latency_ms,
            total_latency_ms,
            completed_at: rebrief_now,
        },
        grounding: LiveSmokeGroundingSummary {
            all_agents_grounded: true,
            grounded_agents_count,
            expected_agents_count,
            grounding_coverage_pct: 100.0,
            verified_citations_count,
            verified_numeric_claims_count,
            discrepancies_count,
        },
        paid_spend_microunits: 0,
        stripped_paid_api_env_var_count: merged_stripped.len(),
        verified_capabilities: vec![LIVE_SMOKE_CAPABILITY.to_string()],
        unverified_capabilities: unverified_set.into_iter().collect(),
        redaction: LiveSmokeRedactionSummary {
            raw_holdings_scrubbed: true,
            prompt_bodies_scrubbed: true,
            credential_markers_scrubbed: true,
            scrubbed_categories: vec![
                "raw_holdings".to_string(),
                "prompt_bodies".to_string(),
                "model_response_bodies".to_string(),
                "credential_markers".to_string(),
                "host_paths".to_string(),
            ],
        },
        receipt_sha256: String::new(),
    };

    // 5. Bind SHA-256 integrity digest and run fail-closed redaction verification.
    evidence_receipt.receipt_sha256 = evidence_receipt.compute_receipt_sha256()?;
    evidence_receipt.verify_integrity()?;

    let mut prompt_fragments: Vec<&str> = vec![SMOKE_INITIAL_PROMPT, SMOKE_REBRIEF_PROMPT];
    prompt_fragments.push(res_v1.lede.headline.as_str());
    prompt_fragments.push(res_v1.lede.summary.as_str());
    prompt_fragments.push(res_v2.lede.headline.as_str());
    prompt_fragments.push(res_v2.lede.summary.as_str());
    for dispatch in res_v1.dispatches.iter().chain(res_v2.dispatches.iter()) {
        prompt_fragments.push(dispatch.summary.as_str());
    }
    verify_receipt_redaction(&evidence_receipt, Some(&book), &prompt_fragments)?;

    // 6. Optional atomic, symlink-safe write of the redacted receipt JSON.
    if let Some(output_path) = &config.receipt_output_path {
        write_receipt_atomic(output_path, &evidence_receipt)?;
    }

    Ok(evidence_receipt)
}

/// Builds a deterministic, fresh local-test-book observation batch anchored to
/// the ingested book's primary equity holding without making any external
/// network requests.
///
/// External market-data, macro, and SEC capabilities are NOT exercised by this
/// batch and remain explicitly listed in [`DEFAULT_UNVERIFIED_LIVE_CAPABILITIES`].
pub fn build_smoke_observation_batch(
    book: &ValidatedPortfolioBook,
    reference_now: DateTime<Utc>,
) -> LiveObservationBatch {
    let primary_holding = book
        .valued_portfolio
        .holdings
        .iter()
        .find(|h| h.asset_class == AssetClass::SingleNameEquity)
        .or_else(|| book.valued_portfolio.holdings.first());

    let symbol = primary_holding
        .map(|h| h.symbol.clone())
        .unwrap_or_else(|| "AAPL".to_string());
    let currency = book.currency.clone();
    let quote_price = primary_holding
        .and_then(|h| h.last_price_cents)
        .map(|cents| (cents as f64) / 100.0)
        .filter(|p| p.is_finite() && *p > 0.0)
        .unwrap_or(200.0);
    let previous_close = ((quote_price * 0.98) * 100.0).round() / 100.0;
    let day_open = ((quote_price * 0.9875) * 100.0).round() / 100.0;
    let day_high = ((quote_price * 1.005) * 100.0).round() / 100.0;
    let day_low = ((quote_price * 0.9825) * 100.0).round() / 100.0;

    let obs_time = reference_now - chrono::Duration::seconds(120);
    let obs_date = obs_time.date_naive();
    let start_date = (obs_time - chrono::Duration::days(330)).date_naive();
    let filing_date = (obs_time - chrono::Duration::days(45)).date_naive();
    let report_date = (obs_time - chrono::Duration::days(75)).date_naive();
    let symbol_lower = symbol.to_ascii_lowercase();

    let mut batch = LiveObservationBatch::new();
    batch.quotes.push(EvidenceEnvelope {
        evidence_id: format!("ev_smoke_quote_{symbol_lower}"),
        provider_id: "local_smoke_quotes".to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Local Smoke Quote Reference".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/quote".to_string(),
        query: format!("symbol={symbol}"),
        observation_time: Some(obs_time),
        retrieved_at: reference_now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(120),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(MarketQuote {
            symbol: symbol.clone(),
            currency: currency.clone(),
            price: quote_price,
            previous_close: Some(previous_close),
            day_open: Some(day_open),
            day_high: Some(day_high),
            day_low: Some(day_low),
            volume: Some(42_000_000),
            exchange: Some("NASDAQ".to_string()),
            market_state: Some("REGULAR".to_string()),
            observation_time: obs_time,
        }),
    });

    batch.ohlcv.push(EvidenceEnvelope {
        evidence_id: format!("ev_smoke_ohlcv_{symbol_lower}_1y"),
        provider_id: "local_smoke_quotes".to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Local Smoke OHLCV Reference".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/ohlcv".to_string(),
        query: format!("range=1y&symbol={symbol}"),
        observation_time: Some(obs_time),
        retrieved_at: reference_now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(120),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(OhlcvSeries {
            symbol: symbol.clone(),
            currency: currency.clone(),
            interval: "1d".to_string(),
            range: "1y".to_string(),
            split_adjusted: true,
            observation_time: obs_time,
            bars: vec![
                OhlcvBar {
                    date: start_date,
                    open: ((quote_price * 0.90) * 100.0).round() / 100.0,
                    high: ((quote_price * 0.91) * 100.0).round() / 100.0,
                    low: ((quote_price * 0.895) * 100.0).round() / 100.0,
                    close: ((quote_price * 0.90) * 100.0).round() / 100.0,
                    adjusted_close: ((quote_price * 0.90) * 100.0).round() / 100.0,
                    volume: 30_000_000,
                },
                OhlcvBar {
                    date: obs_date,
                    open: day_open,
                    high: day_high,
                    low: day_low,
                    close: quote_price,
                    adjusted_close: quote_price,
                    volume: 42_000_000,
                },
            ],
        }),
    });

    batch.macro_series.push(EvidenceEnvelope {
        evidence_id: "ev_smoke_fred_dgs10".to_string(),
        provider_id: "local_smoke_fred".to_string(),
        provider_kind: LiveProviderKind::MacroFred,
        source_name: "Local Smoke Macro Reference".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://fred.example.test/series/observations".to_string(),
        query: "series_id=DGS10".to_string(),
        observation_time: Some(obs_time),
        retrieved_at: reference_now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(120),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(FredSeriesPayload {
            series_id: "DGS10".to_string(),
            units: Some("Percent".to_string()),
            frequency: Some("Daily".to_string()),
            observation_time: obs_time,
            latest_value: 4.32,
            observations: vec![FredObservation {
                date: obs_date,
                value: 4.32,
                realtime_start: None,
                realtime_end: None,
            }],
            omitted_missing_observations: 0,
        }),
    });

    batch.sec_filings.push(EvidenceEnvelope {
        evidence_id: format!("ev_smoke_sec_{symbol_lower}_10k"),
        provider_id: "local_smoke_sec".to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "Local Smoke Filing Reference".to_string(),
        source_kind: EvidenceSourceKind::Filing,
        locator: "https://sec.example.test/submissions".to_string(),
        query: format!("symbol={symbol}"),
        observation_time: Some(obs_time),
        retrieved_at: reference_now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(120),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(SecFilingsPayload {
            symbol: symbol.clone(),
            cik: "0000320193".to_string(),
            observation_time: obs_time,
            filings: vec![SecFilingMetadata {
                accession_number: "0000320193-26-000010".to_string(),
                form_type: SecFormType::Form10K,
                filing_date,
                report_date: Some(report_date),
                document_locator: Some(format!("https://sec.example.test/{symbol_lower}-10k.htm")),
                sections: Vec::new(),
            }],
        }),
    });

    batch.consensus_estimates.push(EvidenceEnvelope {
        evidence_id: format!("ev_smoke_consensus_{symbol_lower}_a"),
        provider_id: "local_smoke_consensus_a".to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "Local Smoke Consensus A".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://consensus-a.example.test/v1/eps".to_string(),
        query: format!("symbol={symbol}"),
        observation_time: Some(obs_time),
        retrieved_at: reference_now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(120),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(ConsensusEstimate {
            symbol: symbol.clone(),
            fiscal_period: "Q4 FY2026".to_string(),
            currency: currency.clone(),
            eps_estimate: 2.15,
            revenue_estimate: Some(95_400_000_000.0),
            analyst_count: Some(38),
            estimate_as_of: obs_time,
        }),
    });

    batch.consensus_estimates.push(EvidenceEnvelope {
        evidence_id: format!("ev_smoke_consensus_{symbol_lower}_b"),
        provider_id: "local_smoke_consensus_b".to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "Local Smoke Consensus B".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://consensus-b.example.test/v1/eps".to_string(),
        query: format!("symbol={symbol}"),
        observation_time: Some(obs_time),
        retrieved_at: reference_now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(120),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(ConsensusEstimate {
            symbol,
            fiscal_period: "Q4 FY2026".to_string(),
            currency,
            eps_estimate: 2.18,
            revenue_estimate: Some(95_400_000_000.0),
            analyst_count: Some(36),
            estimate_as_of: obs_time,
        }),
    });

    batch
}

/// Fail-closed audit proving that a serialized [`LiveSmokeEvidenceReceipt`]
/// contains zero credential markers, zero host paths, zero raw holdings, and
/// zero prompt/model body fragments.
pub fn verify_receipt_redaction(
    receipt: &LiveSmokeEvidenceReceipt,
    book: Option<&ValidatedPortfolioBook>,
    forbidden_prompt_fragments: &[&str],
) -> Result<(), LiveSmokeError> {
    let value = serde_json::to_value(receipt).map_err(|err| LiveSmokeError::Internal {
        reason: sanitize_smoke_diagnostic(&err.to_string()),
    })?;

    let mut non_digest_strings = Vec::new();
    collect_non_digest_strings(&value, "", &mut non_digest_strings);

    for (field_path, text) in &non_digest_strings {
        if contains_sensitive_marker(text) {
            return Err(LiveSmokeError::RedactionViolation {
                reason: format!("credential marker detected in receipt field {field_path}"),
            });
        }
        let lower = text.to_ascii_lowercase();
        for forbidden in FORBIDDEN_RECEIPT_SECRET_SUBSTRINGS {
            if lower.contains(forbidden) {
                return Err(LiveSmokeError::RedactionViolation {
                    reason: format!(
                        "forbidden credential pattern detected in receipt field {field_path}"
                    ),
                });
            }
        }
        for host_marker in FORBIDDEN_RECEIPT_HOST_MARKERS {
            if lower.contains(host_marker) {
                return Err(LiveSmokeError::RedactionViolation {
                    reason: format!(
                        "forbidden host-local path or private domain marker in receipt field {field_path}"
                    ),
                });
            }
        }
    }

    if let Some(book) = book {
        let total_dollars = format!(
            "{:.2}",
            (book.valued_portfolio.total_value_cents as f64) / 100.0
        );
        let total_whole = (book.valued_portfolio.total_value_cents / 100).to_string();
        let total_commas = format_with_commas(book.valued_portfolio.total_value_cents / 100);

        for (field_path, text) in &non_digest_strings {
            let lower = text.to_ascii_lowercase();
            if lower.contains(&total_dollars)
                || lower.contains(&format!("${total_whole}"))
                || lower.contains(&total_commas)
            {
                return Err(LiveSmokeError::RedactionViolation {
                    reason: format!("portfolio total value leaked into receipt field {field_path}"),
                });
            }
            for holding in &book.valued_portfolio.holdings {
                let sym_lower = holding.symbol.to_ascii_lowercase();
                if contains_ascii_word(&lower, &sym_lower) {
                    return Err(LiveSmokeError::RedactionViolation {
                        reason: format!("holding symbol leaked into receipt field {field_path}"),
                    });
                }
                let name_lower = holding.name.trim().to_ascii_lowercase();
                if name_lower.len() >= 3 && lower.contains(&name_lower) {
                    return Err(LiveSmokeError::RedactionViolation {
                        reason: format!("holding name leaked into receipt field {field_path}"),
                    });
                }
                let mv_dollars = format!("{:.2}", (holding.market_value_cents as f64) / 100.0);
                let mv_commas = format_with_commas(holding.market_value_cents / 100);
                if lower.contains(&mv_dollars)
                    || (mv_commas.contains(',') && lower.contains(&mv_commas))
                {
                    return Err(LiveSmokeError::RedactionViolation {
                        reason: format!(
                            "holding market value leaked into receipt field {field_path}"
                        ),
                    });
                }
            }
        }
    }

    for fragment in forbidden_prompt_fragments {
        let trimmed = fragment.trim();
        if trimmed.len() < 8 {
            continue;
        }
        let frag_lower = trimmed.to_ascii_lowercase();
        for (field_path, text) in &non_digest_strings {
            if text.to_ascii_lowercase().contains(&frag_lower) {
                return Err(LiveSmokeError::RedactionViolation {
                    reason: format!("prompt or draft text leaked into receipt field {field_path}"),
                });
            }
        }
    }

    Ok(())
}

/// Atomically writes a validated, redacted [`LiveSmokeEvidenceReceipt`] to
/// `target_path` while rejecting symlinks on the target or any parent segment.
pub fn write_receipt_atomic(
    target_path: &Path,
    receipt: &LiveSmokeEvidenceReceipt,
) -> Result<(), LiveSmokeError> {
    if target_path.as_os_str().is_empty() {
        return Err(LiveSmokeError::ReceiptIo {
            reason: "receipt output path must not be empty".to_string(),
        });
    }
    if target_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(LiveSmokeError::ReceiptIo {
            reason: "receipt output path must not contain '..' parent traversal".to_string(),
        });
    }

    let parent = target_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| LiveSmokeError::ReceiptIo {
            reason: "receipt output path must end with a valid UTF-8 filename".to_string(),
        })?;

    ensure_no_symlink_components(parent)?;
    let parent_meta = std::fs::symlink_metadata(parent).map_err(|_| LiveSmokeError::ReceiptIo {
        reason: "receipt output parent directory does not exist or is unreadable".to_string(),
    })?;
    if !parent_meta.is_dir() || parent_meta.file_type().is_symlink() {
        return Err(LiveSmokeError::ReceiptIo {
            reason: "receipt output parent must be a real non-symlink directory".to_string(),
        });
    }

    if let Ok(existing_meta) = std::fs::symlink_metadata(target_path) {
        if existing_meta.file_type().is_symlink() || existing_meta.is_dir() {
            return Err(LiveSmokeError::ReceiptIo {
                reason: "receipt output target must not be a symlink or directory".to_string(),
            });
        }
    }

    let serialized = receipt.to_pretty_json()?;
    let nonce = RECEIPT_STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let staging_name = format!(".{file_name}.tmp.{}.{nonce}", std::process::id());
    let staging_path = parent.join(staging_name);

    let mut open_opts = OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o600);
        open_opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }

    let mut file = open_opts
        .open(&staging_path)
        .map_err(|_| LiveSmokeError::ReceiptIo {
            reason: "failed to create atomic staging file for receipt".to_string(),
        })?;

    let write_res = file
        .write_all(serialized.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all());
    drop(file);
    if write_res.is_err() {
        let _ = std::fs::remove_file(&staging_path);
        return Err(LiveSmokeError::ReceiptIo {
            reason: "failed to write and sync receipt staging file".to_string(),
        });
    }

    // Re-check target immediately before rename so a symlink cannot be swapped in.
    if let Ok(existing_meta) = std::fs::symlink_metadata(target_path) {
        if existing_meta.file_type().is_symlink() || existing_meta.is_dir() {
            let _ = std::fs::remove_file(&staging_path);
            return Err(LiveSmokeError::ReceiptIo {
                reason: "receipt output target is a symlink or directory".to_string(),
            });
        }
    }

    if std::fs::rename(&staging_path, target_path).is_err() {
        let _ = std::fs::remove_file(&staging_path);
        return Err(LiveSmokeError::ReceiptIo {
            reason: "failed to atomically rename receipt into place".to_string(),
        });
    }

    Ok(())
}

/// Computes the deterministic SHA-256 hex digest of a JSON value using sorted
/// object keys (independent of `serde_json` map ordering features).
pub fn canonical_json_sha256(value: &Value) -> String {
    let mut bytes = Vec::with_capacity(512);
    write_canonical_json(&mut bytes, value);
    hex_lower(&Sha256::digest(&bytes))
}

fn write_canonical_json(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            if let Ok(encoded) = serde_json::to_vec(value) {
                out.extend_from_slice(&encoded);
            }
        }
        Value::Array(items) => {
            out.push(b'[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_canonical_json(out, item);
            }
            out.push(b']');
        }
        Value::Object(map) => {
            out.push(b'{');
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            for (idx, (key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                if let Ok(encoded_key) = serde_json::to_vec(key) {
                    out.extend_from_slice(&encoded_key);
                }
                out.push(b':');
                write_canonical_json(out, val);
            }
            out.push(b'}');
        }
    }
}

fn validate_run_config(config: &LiveSmokeRunConfig) -> Result<(), LiveSmokeError> {
    if !is_safe_model_identifier(&config.model_id) {
        return Err(LiveSmokeError::InvalidConfig {
            reason: "model_id must be a safe non-empty identifier without sensitive markers"
                .to_string(),
        });
    }
    if !is_safe_release_or_build_identifier(&config.build_id) {
        return Err(LiveSmokeError::InvalidConfig {
            reason: "build_id must use safe ASCII letters, digits, hyphens, underscores, or dots"
                .to_string(),
        });
    }
    if config.initial_mandate == config.rebrief_mandate {
        return Err(LiveSmokeError::InvalidConfig {
            reason:
                "rebrief_mandate must differ from initial_mandate to verify mandate re-briefing"
                    .to_string(),
        });
    }
    if config.max_repair_retries > MAX_REPAIR_RETRIES {
        return Err(LiveSmokeError::InvalidConfig {
            reason: format!("max_repair_retries must be <= {MAX_REPAIR_RETRIES}"),
        });
    }
    if config.per_agent_timeout < Duration::from_millis(1)
        || config.per_agent_timeout > Duration::from_secs(120)
    {
        return Err(LiveSmokeError::InvalidConfig {
            reason: "per_agent_timeout must be between 1ms and 120s".to_string(),
        });
    }
    for cap in &config.extra_unverified_capabilities {
        if !is_safe_capability_identifier(cap) {
            return Err(LiveSmokeError::InvalidConfig {
                reason: "extra_unverified_capabilities must use lowercase ASCII letters, digits, and hyphens"
                    .to_string(),
            });
        }
        if cap == LIVE_SMOKE_CAPABILITY {
            return Err(LiveSmokeError::InvalidConfig {
                reason: "extra_unverified_capabilities must not list live-night-wire".to_string(),
            });
        }
    }
    Ok(())
}

fn ingest_smoke_book(
    config: &LiveSmokeRunConfig,
) -> Result<(ValidatedPortfolioBook, String), LiveSmokeError> {
    let format = PortfolioIngestFormat::from_path(&config.book_path).map_err(map_ingest_error)?;
    let raw_text = read_bounded_utf8_file(
        &config.book_path,
        config.allowed_book_root.as_deref(),
        DEFAULT_MAX_PAYLOAD_BYTES,
    )
    .map_err(map_ingest_error)?;
    let book_sha256 = hex_lower(&Sha256::digest(raw_text.as_bytes()));

    let ingest_opts = PortfolioIngestOptions {
        reference_now: config.reference_now,
        max_bytes: DEFAULT_MAX_PAYLOAD_BYTES,
        allowed_root: config.allowed_book_root.clone(),
        risk_band: config.initial_mandate.risk_band,
    };

    let book = match format {
        PortfolioIngestFormat::Json => parse_portfolio_json(&raw_text, &ingest_opts),
        PortfolioIngestFormat::Csv => parse_portfolio_csv(&raw_text, &ingest_opts),
    }
    .map_err(map_ingest_error)?;

    if book.valued_portfolio.holdings.is_empty() {
        return Err(LiveSmokeError::BookIngestionFailed {
            reason: "local test book must contain at least one holding".to_string(),
        });
    }
    if book.valued_portfolio.total_value_cents == SYNTHETIC_DEMO_TOTAL_CENTS {
        return Err(LiveSmokeError::BookIngestionFailed {
            reason: "local test book total must be distinct from the synthetic demo book"
                .to_string(),
        });
    }

    Ok((book, book_sha256))
}

fn verify_two_turn_postconditions(
    res_v1: &LiveNightWireResult,
    res_v2: &LiveNightWireResult,
    history: &LiveBriefingHistory,
) -> Result<(), LiveSmokeError> {
    if res_v1.paid_spend_microunits != 0 {
        return Err(LiveSmokeError::PaidSpendObserved {
            microunits: res_v1.paid_spend_microunits,
        });
    }
    if res_v2.paid_spend_microunits != 0 {
        return Err(LiveSmokeError::PaidSpendObserved {
            microunits: res_v2.paid_spend_microunits,
        });
    }
    if res_v1.visibility != PublicationVisibility::OwnerOnly
        || res_v2.visibility != PublicationVisibility::OwnerOnly
        || res_v1.room_published
        || res_v2.room_published
    {
        return Err(LiveSmokeError::InvariantFailed {
            reason: "private test-book briefings must remain owner_only without room disclosure approval"
                .to_string(),
        });
    }
    if !res_v1.reused_cached_evidence_ids.is_empty() {
        return Err(LiveSmokeError::InvariantFailed {
            reason: "initial synthesis turn must not falsely report LiveFetch envelopes as cached"
                .to_string(),
        });
    }
    if res_v2.reused_cached_evidence_ids.is_empty() {
        return Err(LiveSmokeError::InvariantFailed {
            reason: "mandate re-briefing must reuse fresh cached envelopes from initial synthesis"
                .to_string(),
        });
    }
    let versions = history.all_versions();
    if versions.len() != 2
        || versions[0].version != 1
        || versions[0].status != LiveBriefingStatus::Superseded
        || versions[1].version != 2
        || versions[1].status != LiveBriefingStatus::Current
        || versions[1].supersedes.as_deref() != Some(res_v1.briefing_id.as_str())
    {
        return Err(LiveSmokeError::InvariantFailed {
            reason: "LiveBriefingHistory did not preserve v1 alongside superseded v2".to_string(),
        });
    }
    Ok(())
}

fn compute_build_sha256(build_id: &str) -> String {
    let payload = json!({
        "crate": crate::CRATE_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "build_id": build_id,
        "prompt_schema_version": LIVE_PROMPT_SCHEMA_VERSION,
    });
    canonical_json_sha256(&payload)
}

fn compute_contract_sha256(contract_path: Option<&Path>) -> Result<String, LiveSmokeError> {
    let external_file_sha256 = match contract_path {
        Some(path) => {
            let content = read_bounded_utf8_file(path, None, MAX_SMOKE_CONTRACT_FILE_BYTES)
                .map_err(|_| LiveSmokeError::InvalidConfig {
                    reason: "contract file is unreadable, oversized, or rejected by symlink guard"
                        .to_string(),
                })?;
            Some(hex_lower(&Sha256::digest(content.as_bytes())))
        }
        None => None,
    };
    let payload = json!({
        "contract_id": LIVE_SMOKE_CONTRACT_ID,
        "prompt_schema_version": LIVE_PROMPT_SCHEMA_VERSION,
        "dispatch_draft_schema": dispatch_draft_schema(),
        "lede_draft_schema": lede_draft_schema(),
        "external_contract_file_sha256": external_file_sha256,
    });
    Ok(canonical_json_sha256(&payload))
}

fn collect_non_digest_strings(value: &Value, path: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::String(s) => {
            let is_digest_field = matches!(
                path,
                "build_sha256"
                    | "contract_sha256"
                    | "book_sha256"
                    | "book_canonical_sha256"
                    | "receipt_sha256"
            );
            if !is_digest_field {
                out.push((path.to_string(), s.clone()));
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child = format!("{path}[{idx}]");
                collect_non_digest_strings(item, &child, out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                collect_non_digest_strings(v, &child, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn ensure_no_symlink_components(path: &Path) -> Result<(), LiveSmokeError> {
    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        if matches!(
            component,
            Component::RootDir | Component::Prefix(_) | Component::CurDir
        ) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&cursor).map_err(|_| LiveSmokeError::ReceiptIo {
            reason: "receipt output parent path is missing or inaccessible".to_string(),
        })?;
        if meta.file_type().is_symlink() {
            return Err(LiveSmokeError::ReceiptIo {
                reason: "receipt output parent contains a symlink component".to_string(),
            });
        }
    }
    Ok(())
}

fn map_ingest_error(err: IngestError) -> LiveSmokeError {
    let reason = match err {
        IngestError::PayloadTooLarge { max_bytes, .. } => {
            format!("local test book exceeds maximum allowed size of {max_bytes} bytes")
        }
        IngestError::InvalidUtf8 { .. } => "local test book is not valid UTF-8".to_string(),
        IngestError::SymlinkEscape { .. } => {
            "local test book path rejected by symlink-escape protection".to_string()
        }
        IngestError::Io { .. } => "local test book file could not be read".to_string(),
        IngestError::MalformedCsv { row, .. } => {
            format!("local test book CSV is malformed at row {row}")
        }
        IngestError::MalformedJson { .. } => "local test book JSON is malformed".to_string(),
        IngestError::ValidationFailed { issues } => {
            format!(
                "local test book validation failed with {} issue(s)",
                issues.len()
            )
        }
        IngestError::Finance(_) => "local test book financial valuation failed".to_string(),
    };
    LiveSmokeError::BookIngestionFailed { reason }
}

fn map_orchestration_error(err: OrchestrationError) -> LiveSmokeError {
    match err {
        OrchestrationError::PaidSpendRefused { reason } => LiveSmokeError::PolicyViolation {
            reason: sanitize_smoke_diagnostic(&reason),
        },
        OrchestrationError::DestinationRefused { reason } => LiveSmokeError::PolicyViolation {
            reason: sanitize_smoke_diagnostic(&reason),
        },
        other => LiveSmokeError::OrchestrationFailed {
            reason: sanitize_smoke_diagnostic(&other.to_string()),
        },
    }
}

fn sanitize_smoke_diagnostic(raw: &str) -> String {
    if contains_sensitive_marker(raw) {
        return "[redacted diagnostic]".to_string();
    }
    let lower = raw.to_ascii_lowercase();
    if FORBIDDEN_RECEIPT_SECRET_SUBSTRINGS
        .iter()
        .any(|m| lower.contains(m))
        || FORBIDDEN_RECEIPT_HOST_MARKERS
            .iter()
            .any(|m| lower.contains(m))
    {
        return "[redacted diagnostic]".to_string();
    }
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_SMOKE_DIAGNOSTIC_LEN)
        .collect();
    cleaned.trim().to_string()
}

fn is_safe_capability_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}

fn is_safe_release_or_build_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SAFE_IDENTIFIER_LEN
        && !contains_sensitive_marker(value)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.'))
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && !bytes.windows(2).any(|w| w == b"..")
}

fn is_safe_model_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SAFE_IDENTIFIER_LEN || contains_sensitive_marker(value)
    {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if FORBIDDEN_RECEIPT_SECRET_SUBSTRINGS
        .iter()
        .any(|m| lower.contains(m))
        || FORBIDDEN_RECEIPT_HOST_MARKERS
            .iter()
            .any(|m| lower.contains(m))
    {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'/' | b'-' | b'_' | b'.' | b':'))
}

fn is_64_lowercase_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let hay = haystack.as_bytes();
    let nlen = needle.len();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(needle) {
        let start = offset + pos;
        let end = start + nlen;
        let left_ok = start == 0 || !hay[start - 1].is_ascii_alphanumeric();
        let right_ok = end == hay.len() || !hay[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn format_with_commas(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + usize::from(negative));
    if negative {
        out.push('-');
    }
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

const fn visibility_label(visibility: PublicationVisibility) -> &'static str {
    match visibility {
        PublicationVisibility::OwnerOnly => "owner_only",
        PublicationVisibility::RoomPublished => "room_published",
    }
}

fn duration_to_u64_ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}
