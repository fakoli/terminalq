//! Live five-agent Night Wire orchestrator (`MARA`, `VIGIL`, `QUILL`, `LEDGER`
//! -> `ATLAS`) invoking `terminalq-runtime`'s [`LocalAnvilAdapter`] over
//! loopback `127.0.0.1` OpenAI-compatible HTTP (PRD R010–R012 / D002 / D003 / D006).
//!
//! Guarantees:
//! - Loopback-only (`http://127.0.0.1:<port>`) validated by [`DestinationGuard`];
//!   refuses non-loopback, external, or paid destinations without explicit policy
//!   authorization and enforces `NoPaidSpend` (`paid_spend_microunits == 0`).
//! - Strips ambient `*_API_KEY` / `FORBIDDEN_PAID_API_ENV_VARS` environment
//!   variables via [`sanitized_live_env_vars`] and never reads API keys from the
//!   environment.
//! - Disables native tool execution (`ExecutionRestrictions::privileged_default()`)
//!   and enforces strict JSON-schema structured outputs (`DispatchDraft`,
//!   `LedeDraft`) via `LocalAnvilAdapter`.
//! - Validates every specialist and Chief draft through [`crate::grounding`],
//!   withholding ungrounded/malformed drafts, permitting at most **one** bounded
//!   repair retry with exact discrepancies attached, and enforcing `03-runtime`
//!   D003 strict completion (failing honestly rather than fabricating consensus
//!   or substituting synthetic demo data).
//! - Enforces [`DisclosureBarrier`] read-vs-disclosure consent and mid-run
//!   `RevocationBus` barriers before execution, before delivery, and before
//!   publication/persistence, and supports live versioned mandate re-briefing
//!   reusing fresh non-revoked cached envelopes while preserving prior versions.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionSpec, BotId, BotVersion, DEFAULT_LOCAL_ENDPOINT_ID,
    DisclosureAuthorization, HarnessId, ModelSelection, ProcessingDestination, ProcessingPolicy,
};
use terminalq_domain::bot_run::{
    BotRunId, ExecutionGeneration, MAX_RUN_TIME_BUDGET_MS, TurnBudget, TurnId,
};
use terminalq_domain::identity::{Principal, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::ServiceScope;
use terminalq_domain::room::RoomId;
use terminalq_finance::{
    DEMO_MEGACAP_SYMBOLS, MandateConfig, NightWireAgent, compute_megacap_cluster,
    evaluate_cap_policy,
};
use terminalq_runtime::harness::{
    DEFAULT_LOCAL_ANVIL_HARNESS_ID, DEFAULT_LOCAL_ANVIL_HARNESS_VERSION, DestinationGuard,
    ExecutionRestrictions, HarnessAdapter, HarnessExecutionRequest, HarnessStartError,
    HarnessVersion, LocalAnvilAdapter, LocalAnvilConfig, TerminalOutcomeDetail,
};
use terminalq_runtime::revocation_bus::{
    AccountRef, DisclosureAudienceScope, ReauthorizationStage,
    RevocationReason as RuntimeRevocationReason,
};
use thiserror::Error;

use crate::adapters::{EvidenceCacheStatus, EvidenceFreshnessStatus, LiveProviderKind};
use crate::conflict_ledger::{
    ConflictLedgerConfig, ConflictLedgerError, ConflictLedgerReport, LiveObservationBatch,
    aggregate_conflict_ledger,
};
use crate::disclosure::{
    DisclosureBarrier, DisclosureGateOutcome, LiveAccessContext, LiveBriefingHistory,
    PendingDisclosureRequirement, PublicationVisibility, VerifiedDisclosureApproval,
    collect_reusable_fresh_evidence_ids,
};
use crate::grounding::{
    GroundingAuthority, GroundingDiscrepancy, GroundingError, GroundingReport, MAX_REPAIR_RETRIES,
    validate_dispatch_draft, validate_lede_draft,
};
use crate::portfolio_ingest::{ValidatedPortfolioBook, hex_lower};
use crate::prompts::{
    AuthorizedPortfolioPromptContext, DispatchDraft, LedeDraft, PromptDraftError, VersionedPrompt,
    build_chief_prompt, build_repair_prompt, build_specialist_prompt,
    parse_dispatch_draft_from_contribution, parse_lede_draft_from_contribution,
};

/// Default per-agent timeout for loopback local Anvil router invocations.
pub const DEFAULT_LIVE_AGENT_TIMEOUT: Duration = Duration::from_secs(30);

/// Default per-agent token budget for structured specialist/Chief drafts.
pub const DEFAULT_LIVE_AGENT_TOKEN_BUDGET: u64 = 4096;

/// Canonical parallel specialist execution order (PRD R010).
pub const PARALLEL_SPECIALISTS: [NightWireAgent; 4] = [
    NightWireAgent::Mara,
    NightWireAgent::Vigil,
    NightWireAgent::Quill,
    NightWireAgent::Ledger,
];

/// Cost boundary enforced on live Night Wire execution (PRD R010 / D002).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveCostBoundary {
    /// Strictly `$0.00` paid API spend; refuses all paid destinations.
    NoPaidSpend,
}

/// Strips all ambient paid-API credential environment variables (`*_API_KEY` and
/// [`terminalq_runtime::harness::FORBIDDEN_PAID_API_ENV_VARS`]) from an
/// environment map so ambient keys never activate paid or external destinations.
pub fn sanitized_live_env_vars<'a>(
    vars: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> BTreeMap<String, String> {
    vars.into_iter()
        .filter(|(key, _)| !DestinationGuard::is_forbidden_paid_env_var(key))
        .map(|(key, val)| (key.to_string(), val.to_string()))
        .collect()
}

/// Returns the list of currently present forbidden paid-API environment variable
/// names from an environment snapshot (for audit/telemetry without ever reading
/// or returning their values).
pub fn detect_stripped_paid_api_env_names<'a>(
    var_names: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let mut found: Vec<String> = var_names
        .into_iter()
        .filter(|name| DestinationGuard::is_forbidden_paid_env_var(name))
        .map(ToOwned::to_owned)
        .collect();
    found.sort();
    found.dedup();
    found
}

/// Configuration for [`LiveNightWireOrchestrator`].
#[derive(Clone)]
pub struct LiveOrchestratorConfig {
    /// Must be canonical IPv4 loopback `http://127.0.0.1:<port>[/base]`.
    pub endpoint_url: String,
    pub local_endpoint_id: String,
    pub model_id: String,
    pub cost_boundary: LiveCostBoundary,
    /// Optional explicit destination override; non-local or paid destinations
    /// are refused fail-closed without explicit policy authorization.
    pub requested_destination: Option<ProcessingDestination>,
    /// Optional explicit disclosure authorization for an external destination.
    pub external_disclosure_authorization: Option<DisclosureAuthorization>,
    pub external_disclosure_data_scope: Option<String>,
    pub per_agent_timeout: Duration,
    pub per_agent_token_budget: u64,
    /// Bounded repair retry budget (`0` or `1`; values `> 1` fail closed).
    pub max_repair_retries: u8,
    pub local_router_auth_header: Option<String>,
}

impl std::fmt::Debug for LiveOrchestratorConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveOrchestratorConfig")
            .field("endpoint_url", &self.endpoint_url)
            .field("local_endpoint_id", &self.local_endpoint_id)
            .field("model_id", &self.model_id)
            .field("cost_boundary", &self.cost_boundary)
            .field("requested_destination", &self.requested_destination)
            .field("per_agent_timeout", &self.per_agent_timeout)
            .field("per_agent_token_budget", &self.per_agent_token_budget)
            .field("max_repair_retries", &self.max_repair_retries)
            .field(
                "local_router_auth_header",
                &self.local_router_auth_header.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl LiveOrchestratorConfig {
    /// Creates a strict local-loopback, zero-paid-spend configuration targeting
    /// `http://127.0.0.1:<port>` with `max_repair_retries = 1`.
    pub fn loopback(endpoint_url: impl Into<String>, model_id: impl Into<String>) -> Self {
        Self {
            endpoint_url: endpoint_url.into(),
            local_endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_string(),
            model_id: model_id.into(),
            cost_boundary: LiveCostBoundary::NoPaidSpend,
            requested_destination: None,
            external_disclosure_authorization: None,
            external_disclosure_data_scope: None,
            per_agent_timeout: DEFAULT_LIVE_AGENT_TIMEOUT,
            per_agent_token_budget: DEFAULT_LIVE_AGENT_TOKEN_BUDGET,
            max_repair_retries: MAX_REPAIR_RETRIES,
            local_router_auth_header: None,
        }
    }

    pub fn with_per_agent_timeout(mut self, timeout: Duration) -> Self {
        self.per_agent_timeout = timeout;
        self
    }

    pub fn with_max_repair_retries(mut self, retries: u8) -> Self {
        self.max_repair_retries = retries;
        self
    }

    pub fn with_requested_destination(mut self, destination: ProcessingDestination) -> Self {
        self.requested_destination = Some(destination);
        self
    }

    pub fn with_local_router_auth_header(mut self, header: impl Into<String>) -> Self {
        self.local_router_auth_header = Some(header.into());
        self
    }
}

/// Authorized private portfolio context attached to a live Night Wire convening.
#[derive(Debug, Clone)]
pub struct LivePortfolioContext {
    pub book: ValidatedPortfolioBook,
    pub service_binding_id: String,
    pub account_ref: Option<AccountRef>,
    pub grant_id: Option<String>,
    pub portfolio_evidence_id: String,
}

/// Request packet for a live five-agent Night Wire convening.
#[derive(Debug, Clone)]
pub struct LiveNightWireRequest {
    pub room_id: RoomId,
    pub owner_principal: Principal,
    pub turn_id: TurnId,
    pub execution_generation: ExecutionGeneration,
    pub user_prompt: String,
    pub mandate: MandateConfig,
    pub policy_version: u64,
    pub enqueued_epoch: u64,
    pub now: DateTime<Utc>,
    pub observations: LiveObservationBatch,
    pub conflict_ledger_config: ConflictLedgerConfig,
    pub portfolio_context: Option<LivePortfolioContext>,
    pub target_audience: DisclosureAudienceScope,
    /// Optional invocation-bound `disclosure_id` authorizing room publication
    /// of private portfolio findings for the exact summary & audience.
    pub disclosure_id: Option<String>,
    /// Live provider kinds required to have at least one non-unavailable
    /// observation; missing required sources trigger D003 strict completion failure.
    pub required_provider_kinds: Vec<LiveProviderKind>,
}

/// Per-agent execution and grounding audit receipt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveAgentExecutionReceipt {
    pub agent: NightWireAgent,
    pub run_id: String,
    pub attempts: u8,
    pub repair_retry_used: bool,
    pub selected_model: String,
    pub actual_model: String,
    pub tokens_used: u64,
    pub elapsed_ms: u64,
    pub grounding_report: GroundingReport,
}

/// Diagnostic recorded when a specialist or Chief fails schema, grounding, or
/// runtime execution under D003 strict completion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentFailureDiagnostic {
    pub agent: NightWireAgent,
    pub attempts: u8,
    pub reason: String,
    pub discrepancies: Vec<GroundingDiscrepancy>,
}

/// Successful grounded live five-agent Night Wire convening output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveNightWireResult {
    pub briefing_id: String,
    pub room_id: String,
    pub turn_id: String,
    pub mandate: MandateConfig,
    /// Four validated specialist dispatches in canonical order (`MARA`, `VIGIL`, `QUILL`, `LEDGER`).
    pub dispatches: Vec<DispatchDraft>,
    /// Validated `ATLAS` Chief synthesis lede.
    pub lede: LedeDraft,
    pub conflict_ledger: ConflictLedgerReport,
    pub visibility: PublicationVisibility,
    pub room_published: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disclosure_approval: Option<VerifiedDisclosureApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_disclosure: Option<PendingDisclosureRequirement>,
    pub agent_receipts: Vec<LiveAgentExecutionReceipt>,
    /// Guaranteed `0` under `LiveCostBoundary::NoPaidSpend`.
    pub paid_spend_microunits: u64,
    pub reused_cached_evidence_ids: Vec<String>,
    pub stripped_paid_api_env_vars: Vec<String>,
    pub generated_at: DateTime<Utc>,
}

/// Fail-closed orchestration errors enforcing D002 (local-only, zero paid spend),
/// D003 (strict completion), and D006 (immediate revocation barriers).
#[derive(Debug, Clone, PartialEq, Error)]
pub enum OrchestrationError {
    #[error("invalid live orchestrator configuration: {reason}")]
    InvalidConfig { reason: String },

    #[error("processing destination refused: {reason}")]
    DestinationRefused { reason: String },

    #[error("paid API spend refused under NoPaidSpend policy: {reason}")]
    PaidSpendRefused { reason: String },

    #[error("invalid live Night Wire request: {reason}")]
    InvalidRequest { reason: String },

    #[error("live execution blocked by revocation at {stage}: {reason:?}")]
    Revoked {
        stage: ReauthorizationStage,
        reason: RuntimeRevocationReason,
    },

    #[error("strict completion failed ({summary})")]
    StrictCompletionFailed {
        missing_sources: Vec<String>,
        failed_agents: Vec<AgentFailureDiagnostic>,
        summary: String,
    },

    #[error("conflict ledger aggregation failed: {0}")]
    ConflictLedger(#[from] ConflictLedgerError),

    #[error("grounding authority setup failed: {0}")]
    Grounding(#[from] GroundingError),
}

/// Live five-agent Night Wire orchestrator wired to `terminalq-runtime`'s
/// [`LocalAnvilAdapter`] and [`DisclosureBarrier`].
pub struct LiveNightWireOrchestrator {
    config: LiveOrchestratorConfig,
    adapter: LocalAnvilAdapter,
    barrier: Arc<DisclosureBarrier>,
    model_selection: ModelSelection,
    harness_id: HarnessId,
}

impl std::fmt::Debug for LiveNightWireOrchestrator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveNightWireOrchestrator")
            .field("config", &self.config)
            .field("adapter", &self.adapter)
            .field("barrier", &self.barrier)
            .finish()
    }
}

impl LiveNightWireOrchestrator {
    /// Constructs a validated live orchestrator backed directly by
    /// `terminalq-runtime`'s [`LocalAnvilAdapter`].
    ///
    /// Fails closed on any non-loopback URL, paid/external destination without
    /// policy authorization, invalid repair retry count (`> 1`), or invalid
    /// model/timeout configuration.
    pub fn new(
        config: LiveOrchestratorConfig,
        barrier: Arc<DisclosureBarrier>,
    ) -> Result<Self, OrchestrationError> {
        if config.max_repair_retries > MAX_REPAIR_RETRIES {
            return Err(OrchestrationError::InvalidConfig {
                reason: format!(
                    "max_repair_retries ({}) exceeds hard limit of {MAX_REPAIR_RETRIES}",
                    config.max_repair_retries
                ),
            });
        }
        if config.per_agent_timeout.is_zero()
            || config.per_agent_timeout > Duration::from_millis(MAX_RUN_TIME_BUDGET_MS)
        {
            return Err(OrchestrationError::InvalidConfig {
                reason: "per_agent_timeout must be > 0 and <= 120s".to_string(),
            });
        }
        if config.per_agent_token_budget == 0 || config.per_agent_token_budget > i64::MAX as u64 {
            return Err(OrchestrationError::InvalidConfig {
                reason: "per_agent_token_budget must be positive and SQLite-compatible".to_string(),
            });
        }

        // Enforce destination and NoPaidSpend policy before creating adapter.
        if let Some(dest) = &config.requested_destination {
            match dest {
                ProcessingDestination::PaidApi { provider_id, .. } => {
                    return Err(OrchestrationError::PaidSpendRefused {
                        reason: format!(
                            "paid API destination {provider_id:?} is forbidden under NoPaidSpend"
                        ),
                    });
                }
                ProcessingDestination::External { destination_id } => {
                    return Err(OrchestrationError::DestinationRefused {
                        reason: format!(
                            "external destination {destination_id:?} is refused without explicit policy authorization (local loopback 127.0.0.1 only in v1)"
                        ),
                    });
                }
                ProcessingDestination::Local { endpoint_id } => {
                    if endpoint_id != &config.local_endpoint_id {
                        return Err(OrchestrationError::DestinationRefused {
                            reason: format!(
                                "local destination {endpoint_id:?} does not match configured endpoint {:?}",
                                config.local_endpoint_id
                            ),
                        });
                    }
                }
            }
        }

        // Validate canonical IPv4 loopback URL (`http://127.0.0.1:<port>`).
        DestinationGuard::validate_loopback_url(&config.endpoint_url).map_err(|err| {
            OrchestrationError::DestinationRefused {
                reason: err.to_string(),
            }
        })?;

        let model_selection = ModelSelection::new(&config.local_endpoint_id, &config.model_id)
            .map_err(|err| OrchestrationError::InvalidConfig {
                reason: err.to_string(),
            })?;

        let harness_id = HarnessId::parse(DEFAULT_LOCAL_ANVIL_HARNESS_ID).map_err(|err| {
            OrchestrationError::InvalidConfig {
                reason: err.to_string(),
            }
        })?;
        let harness_version =
            HarnessVersion::parse(DEFAULT_LOCAL_ANVIL_HARNESS_VERSION).map_err(|err| {
                OrchestrationError::InvalidConfig {
                    reason: err.to_string(),
                }
            })?;

        let mut adapter_cfg = LocalAnvilConfig::loopback(&config.endpoint_url)
            .with_harness_id(harness_id.clone())
            .with_harness_version(harness_version)
            .with_local_endpoint_id(&config.local_endpoint_id)
            .with_allowed_models(vec![model_selection.clone()])
            .with_request_timeout(config.per_agent_timeout);
        if let Some(auth) = &config.local_router_auth_header {
            adapter_cfg = adapter_cfg.with_local_router_auth_header(auth.clone());
        }

        let adapter = LocalAnvilAdapter::new(adapter_cfg).map_err(|err| {
            OrchestrationError::DestinationRefused {
                reason: err.to_string(),
            }
        })?;

        Ok(Self {
            config,
            adapter,
            barrier,
            model_selection,
            harness_id,
        })
    }

    /// Returns a reference to the underlying [`LocalAnvilAdapter`].
    pub fn adapter(&self) -> &LocalAnvilAdapter {
        &self.adapter
    }

    /// Returns a reference to the attached [`DisclosureBarrier`].
    pub fn barrier(&self) -> &Arc<DisclosureBarrier> {
        &self.barrier
    }

    /// Executes a full live five-agent Night Wire convening (`MARA`, `VIGIL`,
    /// `QUILL`, `LEDGER` in parallel -> `ATLAS` Chief synthesis) with grounding
    /// validation, at most one bounded repair retry, strict completion (D003),
    /// and separate read-vs-disclosure consent & revocation barriers (D006).
    pub async fn convene(
        &self,
        request: LiveNightWireRequest,
    ) -> Result<LiveNightWireResult, OrchestrationError> {
        if request.owner_principal.kind() != PrincipalKind::Human {
            return Err(OrchestrationError::InvalidRequest {
                reason: "owner_principal must be a human principal".to_string(),
            });
        }
        if request.policy_version == 0 {
            return Err(OrchestrationError::InvalidRequest {
                reason: "policy_version must be >= 1".to_string(),
            });
        }
        if request.user_prompt.trim().is_empty() {
            return Err(OrchestrationError::InvalidRequest {
                reason: "user_prompt must not be blank".to_string(),
            });
        }

        // Audit ambient paid-API env var names that are ignored/stripped (never reading values).
        let ambient_names: Vec<String> = std::env::vars_os()
            .filter_map(|(k, _)| k.into_string().ok())
            .collect();
        let stripped_paid_api_env_vars =
            detect_stripped_paid_api_env_names(ambient_names.iter().map(String::as_str));

        // Build base access context for pre-execution revocation gate.
        let mut required_scopes = BTreeSet::new();
        if request.portfolio_context.is_some() {
            if let Ok(scope) = ServiceScope::parse("portfolio.read") {
                required_scopes.insert(scope);
            }
        }
        let base_access = LiveAccessContext {
            operation_id: format!("op_nw_{}", request.turn_id.as_str()),
            owner_principal_id: request.owner_principal.id().clone(),
            acting_bot_id: bot_id_for_agent(NightWireAgent::Atlas)?,
            room_id: request.room_id.clone(),
            service_binding_id: request
                .portfolio_context
                .as_ref()
                .map(|p| p.service_binding_id.clone()),
            account_ref: request
                .portfolio_context
                .as_ref()
                .and_then(|p| p.account_ref.clone()),
            grant_id: request
                .portfolio_context
                .as_ref()
                .and_then(|p| p.grant_id.clone()),
            required_scopes: required_scopes.clone(),
            policy_version: request.policy_version,
            enqueued_epoch: request.enqueued_epoch,
            now: request.now,
        };

        // Pre-execution revocation barrier: blocks immediately before any model call.
        self.barrier
            .check_pre_execution(&base_access)
            .map_err(|denied| OrchestrationError::Revoked {
                stage: denied.stage,
                reason: denied.reason,
            })?;

        // Enforce D003 strict completion on required evidence sources BEFORE model calls.
        if request.observations.total_envelopes() == 0 && request.portfolio_context.is_none() {
            return Err(OrchestrationError::StrictCompletionFailed {
                missing_sources: vec!["all_evidence_sources".to_string()],
                failed_agents: Vec::new(),
                summary: "cannot convene live Night Wire with zero authorized evidence sources"
                    .to_string(),
            });
        }
        let missing_sources = check_required_sources(
            &request.observations,
            &request.required_provider_kinds,
            request.portfolio_context.is_some(),
        );
        if !missing_sources.is_empty() {
            return Err(OrchestrationError::StrictCompletionFailed {
                summary: format!(
                    "required live source(s) missing or unavailable: {}",
                    missing_sources.join(", ")
                ),
                missing_sources,
                failed_agents: Vec::new(),
            });
        }

        // Compute server-owned terminalq-finance analytics for active mandate.
        let portfolio_calc = match &request.portfolio_context {
            Some(pctx) => {
                let cap_eval =
                    evaluate_cap_policy(&pctx.book.valued_portfolio, request.mandate.risk_band)
                        .map_err(GroundingError::Finance)?;
                let megacap =
                    compute_megacap_cluster(&pctx.book.valued_portfolio, DEMO_MEGACAP_SYMBOLS);
                Some((pctx, cap_eval, megacap))
            }
            None => None,
        };

        // Aggregate conflict-first provenance ledger over live observations.
        let mut batch_for_ledger = request.observations.clone();
        if let Some((_, ref cap_eval, _)) = portfolio_calc {
            batch_for_ledger.cap_evaluation = Some(cap_eval.clone());
        }
        let conflict_ledger = aggregate_conflict_ledger(
            &batch_for_ledger,
            &request.conflict_ledger_config,
            request.now,
        )?;

        // Track any fresh cached envelopes reused on this run.
        let reused_cached_evidence_ids = collect_cached_evidence_ids(&request.observations);

        // Build public-only authority (MARA, QUILL, LEDGER) and full authority (VIGIL, ATLAS).
        let portfolio_pair = request
            .portfolio_context
            .as_ref()
            .map(|p| (&p.book, p.portfolio_evidence_id.as_str()));

        let public_authority = GroundingAuthority::from_live_context(
            &request.observations,
            &conflict_ledger,
            request.mandate,
            portfolio_pair,
            false,
        )?;
        let private_authority = GroundingAuthority::from_live_context(
            &request.observations,
            &conflict_ledger,
            request.mandate,
            portfolio_pair,
            portfolio_pair.is_some(),
        )?;

        let portfolio_prompt_ctx = portfolio_calc.as_ref().map(|(pctx, cap_eval, megacap)| {
            AuthorizedPortfolioPromptContext {
                service_binding_id: &pctx.service_binding_id,
                portfolio_evidence_id: &pctx.portfolio_evidence_id,
                book: &pctx.book,
                cap_evaluation: cap_eval,
                megacap_cluster: megacap,
            }
        });

        // Phase 1: Convene MARA, VIGIL, QUILL, LEDGER concurrently.
        let mara_fut = self.run_specialist(
            NightWireAgent::Mara,
            &request,
            &conflict_ledger,
            &public_authority,
            None,
            &base_access,
        );
        let vigil_fut = self.run_specialist(
            NightWireAgent::Vigil,
            &request,
            &conflict_ledger,
            &private_authority,
            portfolio_prompt_ctx.as_ref(),
            &base_access,
        );
        let quill_fut = self.run_specialist(
            NightWireAgent::Quill,
            &request,
            &conflict_ledger,
            &public_authority,
            None,
            &base_access,
        );
        let ledger_fut = self.run_specialist(
            NightWireAgent::Ledger,
            &request,
            &conflict_ledger,
            &public_authority,
            None,
            &base_access,
        );

        let (mara_res, vigil_res, quill_res, ledger_res) =
            tokio::join!(mara_fut, vigil_fut, quill_fut, ledger_fut);

        let mut dispatches = Vec::with_capacity(4);
        let mut agent_receipts = Vec::with_capacity(5);
        let mut failed_agents = Vec::new();
        let mut revocation_err: Option<(ReauthorizationStage, RuntimeRevocationReason)> = None;

        for result in [mara_res, vigil_res, quill_res, ledger_res] {
            match result {
                Ok((draft, receipt)) => {
                    dispatches.push(draft);
                    agent_receipts.push(receipt);
                }
                Err(AgentRunError::Revoked { stage, reason }) => {
                    if revocation_err.is_none() {
                        revocation_err = Some((stage, reason));
                    }
                }
                Err(AgentRunError::Failed(diag)) => {
                    failed_agents.push(diag);
                }
            }
        }
        if let Some((stage, reason)) = revocation_err {
            return Err(OrchestrationError::Revoked { stage, reason });
        }

        // Strict completion check (D003) before Phase 2 ATLAS synthesis.
        if !failed_agents.is_empty() {
            let names: Vec<&str> = failed_agents.iter().map(|f| f.agent.callsign()).collect();
            return Err(OrchestrationError::StrictCompletionFailed {
                missing_sources: Vec::new(),
                summary: format!(
                    "specialist(s) failed grounding or execution after bounded repair retry: {}",
                    names.join(", ")
                ),
                failed_agents,
            });
        }

        // Mid-run revocation barrier before Phase 2 ATLAS synthesis.
        self.barrier
            .check_pre_execution(&base_access)
            .map_err(|denied| OrchestrationError::Revoked {
                stage: denied.stage,
                reason: denied.reason,
            })?;

        // Phase 2: ATLAS Chief synthesis over all 4 grounded specialist dispatches.
        let (lede, atlas_receipt) = match self
            .run_chief(
                &request,
                &dispatches,
                &conflict_ledger,
                &private_authority,
                portfolio_prompt_ctx.as_ref(),
                &base_access,
            )
            .await
        {
            Ok(ok) => ok,
            Err(AgentRunError::Revoked { stage, reason }) => {
                return Err(OrchestrationError::Revoked { stage, reason });
            }
            Err(AgentRunError::Failed(diag)) => {
                return Err(OrchestrationError::StrictCompletionFailed {
                    missing_sources: Vec::new(),
                    summary: format!("ATLAS Chief synthesis failed: {}", diag.reason),
                    failed_agents: vec![diag],
                });
            }
        };
        agent_receipts.push(atlas_receipt);

        // Phase 3: Disclosure barrier & final revocation gate before publication.
        let contains_private = lede.contains_private_portfolio
            || dispatches.iter().any(|d| d.contains_private_portfolio);
        let atlas_run_id = agent_receipts
            .last()
            .map(|r| r.run_id.as_str())
            .unwrap_or(request.turn_id.as_str());

        let gate_outcome = self
            .barrier
            .evaluate_publication(
                &base_access,
                contains_private,
                atlas_run_id,
                &lede.summary,
                request.target_audience,
                request.disclosure_id.as_deref(),
            )
            .await;

        let (visibility, room_published, disclosure_approval, pending_disclosure) =
            match gate_outcome {
                DisclosureGateOutcome::BlockedByRevocation { stage, reason } => {
                    return Err(OrchestrationError::Revoked { stage, reason });
                }
                DisclosureGateOutcome::RoomPublished { approval } => {
                    (PublicationVisibility::RoomPublished, true, approval, None)
                }
                DisclosureGateOutcome::OwnerVisibleOnly { requirement } => (
                    PublicationVisibility::OwnerOnly,
                    false,
                    None,
                    Some(requirement),
                ),
            };

        let briefing_id = deterministic_briefing_id(
            request.room_id.as_str(),
            request.turn_id.as_str(),
            request.mandate,
            request.now,
        );

        Ok(LiveNightWireResult {
            briefing_id,
            room_id: request.room_id.as_str().to_string(),
            turn_id: request.turn_id.as_str().to_string(),
            mandate: request.mandate,
            dispatches,
            lede,
            conflict_ledger,
            visibility,
            room_published,
            disclosure_approval,
            pending_disclosure,
            agent_receipts,
            paid_spend_microunits: 0,
            reused_cached_evidence_ids,
            stripped_paid_api_env_vars,
            generated_at: request.now,
        })
    }

    /// Executes a live versioned mandate re-briefing reusing verified fresh
    /// non-revoked cached [`EvidenceEnvelope`]s while preserving all prior
    /// briefing versions intact in [`LiveBriefingHistory`] (PRD R011 / R012).
    pub async fn rebrief_for_mandate(
        &self,
        history: &mut LiveBriefingHistory,
        mut request: LiveNightWireRequest,
        new_mandate: MandateConfig,
    ) -> Result<LiveNightWireResult, OrchestrationError> {
        if request.room_id.as_str() != history.room_id() {
            return Err(OrchestrationError::InvalidRequest {
                reason: format!(
                    "rebrief room_id {:?} does not match LiveBriefingHistory room_id {:?}",
                    request.room_id.as_str(),
                    history.room_id()
                ),
            });
        }
        // Verify revocation gate before reusing any cached envelopes.
        let mut required_scopes = BTreeSet::new();
        if request.portfolio_context.is_some() {
            if let Ok(scope) = ServiceScope::parse("portfolio.read") {
                required_scopes.insert(scope);
            }
        }
        let access = LiveAccessContext {
            operation_id: format!("op_rebrief_{}", request.turn_id.as_str()),
            owner_principal_id: request.owner_principal.id().clone(),
            acting_bot_id: bot_id_for_agent(NightWireAgent::Atlas)?,
            room_id: request.room_id.clone(),
            service_binding_id: request
                .portfolio_context
                .as_ref()
                .map(|p| p.service_binding_id.clone()),
            account_ref: request
                .portfolio_context
                .as_ref()
                .and_then(|p| p.account_ref.clone()),
            grant_id: request
                .portfolio_context
                .as_ref()
                .and_then(|p| p.grant_id.clone()),
            required_scopes,
            policy_version: request.policy_version,
            enqueued_epoch: request.enqueued_epoch,
            now: request.now,
        };

        let mut reused_fresh = Vec::new();
        reused_fresh.extend(
            collect_reusable_fresh_evidence_ids(
                &request.observations.quotes,
                &self.barrier,
                &access,
            )
            .map_err(|d| OrchestrationError::Revoked {
                stage: d.stage,
                reason: d.reason,
            })?,
        );
        reused_fresh.extend(
            collect_reusable_fresh_evidence_ids(
                &request.observations.ohlcv,
                &self.barrier,
                &access,
            )
            .map_err(|d| OrchestrationError::Revoked {
                stage: d.stage,
                reason: d.reason,
            })?,
        );
        reused_fresh.extend(
            collect_reusable_fresh_evidence_ids(
                &request.observations.macro_series,
                &self.barrier,
                &access,
            )
            .map_err(|d| OrchestrationError::Revoked {
                stage: d.stage,
                reason: d.reason,
            })?,
        );
        reused_fresh.extend(
            collect_reusable_fresh_evidence_ids(
                &request.observations.sec_filings,
                &self.barrier,
                &access,
            )
            .map_err(|d| OrchestrationError::Revoked {
                stage: d.stage,
                reason: d.reason,
            })?,
        );
        reused_fresh.extend(
            collect_reusable_fresh_evidence_ids(
                &request.observations.consensus_estimates,
                &self.barrier,
                &access,
            )
            .map_err(|d| OrchestrationError::Revoked {
                stage: d.stage,
                reason: d.reason,
            })?,
        );
        reused_fresh.sort();
        reused_fresh.dedup();

        // Mark fresh cached envelopes as CacheHit for re-briefing provenance.
        mark_fresh_envelopes_as_reused_cache(&mut request.observations);
        request.mandate = new_mandate;

        // Re-run full live 5-agent orchestration under the new mandate.
        let mut result = self.convene(request).await?;
        result.reused_cached_evidence_ids = reused_fresh.clone();

        // Append versioned briefing to history while preserving prior versions verbatim.
        history.record_version(
            result.briefing_id.clone(),
            result.mandate,
            result.generated_at,
            result.visibility,
            result.lede.source_binding_id.clone(),
            reused_fresh,
            result.lede.clone(),
            result.dispatches.clone(),
            result.disclosure_approval.clone(),
            result.pending_disclosure.clone(),
        );

        Ok(result)
    }

    async fn run_specialist(
        &self,
        agent: NightWireAgent,
        request: &LiveNightWireRequest,
        conflict_ledger: &ConflictLedgerReport,
        authority: &GroundingAuthority,
        portfolio_ctx: Option<&AuthorizedPortfolioPromptContext<'_>>,
        base_access: &LiveAccessContext,
    ) -> Result<(DispatchDraft, LiveAgentExecutionReceipt), AgentRunError> {
        let base_prompt = build_specialist_prompt(
            agent,
            &request.user_prompt,
            request.mandate,
            &request.observations,
            conflict_ledger,
            portfolio_ctx,
        )
        .map_err(|err| {
            AgentRunError::Failed(AgentFailureDiagnostic {
                agent,
                attempts: 0,
                reason: err.to_string(),
                discrepancies: Vec::new(),
            })
        })?;

        let contains_private = portfolio_ctx.is_some();
        let source_binding_id = portfolio_ctx.map(|p| p.service_binding_id.to_string());

        let mut agent_access = base_access.clone();
        agent_access.operation_id = format!(
            "op_nw_{}_{}",
            request.turn_id.as_str(),
            agent.callsign().to_ascii_lowercase()
        );
        agent_access.acting_bot_id = bot_id_for_agent(agent).map_err(|err| {
            AgentRunError::Failed(AgentFailureDiagnostic {
                agent,
                attempts: 0,
                reason: err.to_string(),
                discrepancies: Vec::new(),
            })
        })?;
        if !contains_private {
            agent_access.service_binding_id = None;
            agent_access.account_ref = None;
            agent_access.grant_id = None;
            agent_access.required_scopes.clear();
        }

        let max_attempts = 1 + self.config.max_repair_retries;
        let mut current_prompt = base_prompt.clone();
        let mut last_discrepancies: Vec<GroundingDiscrepancy> = Vec::new();
        let mut last_reason = String::new();
        let mut total_tokens = 0_u64;
        let mut total_elapsed = 0_u64;

        for attempt in 1..=max_attempts {
            // Re-check revocation before each attempt.
            self.barrier
                .check_pre_execution(&agent_access)
                .map_err(|denied| AgentRunError::Revoked {
                    stage: denied.stage,
                    reason: denied.reason,
                })?;

            let run_id = make_run_id(&request.turn_id, agent, attempt)?;
            let exec = self
                .invoke_adapter_once(&current_prompt, request, &run_id, &agent_access)
                .await?;
            total_tokens = total_tokens.saturating_add(exec.tokens_used);
            total_elapsed = total_elapsed.saturating_add(exec.elapsed_ms);

            // Re-check revocation immediately after model response before parsing/delivery.
            self.barrier
                .check_pre_delivery(&agent_access)
                .map_err(|denied| AgentRunError::Revoked {
                    stage: denied.stage,
                    reason: denied.reason,
                })?;

            match exec.outcome {
                SingleInvokeOutcome::Payload {
                    payload,
                    actual_model,
                } => {
                    match parse_dispatch_draft_from_contribution(
                        agent,
                        &payload,
                        contains_private,
                        source_binding_id.clone(),
                    ) {
                        Ok(draft) => {
                            let report = validate_dispatch_draft(&draft, authority);
                            if report.passed {
                                return Ok((
                                    draft,
                                    LiveAgentExecutionReceipt {
                                        agent,
                                        run_id: run_id.as_str().to_string(),
                                        attempts: attempt,
                                        repair_retry_used: attempt > 1,
                                        selected_model: self.model_selection.model_id().to_string(),
                                        actual_model,
                                        tokens_used: total_tokens,
                                        elapsed_ms: total_elapsed,
                                        grounding_report: report,
                                    },
                                ));
                            }
                            last_discrepancies = report.discrepancies.clone();
                            last_reason = format!(
                                "{} draft failed grounding with {} discrepancy(ies)",
                                agent.callsign(),
                                report.discrepancies.len()
                            );
                            if attempt < max_attempts {
                                current_prompt = build_repair_prompt(
                                    &base_prompt,
                                    Some(&payload),
                                    &report.discrepancies,
                                )
                                .map_err(|err| {
                                    AgentRunError::Failed(AgentFailureDiagnostic {
                                        agent,
                                        attempts: attempt,
                                        reason: err.to_string(),
                                        discrepancies: last_discrepancies.clone(),
                                    })
                                })?;
                                continue;
                            }
                        }
                        Err(parse_err) => {
                            let disc = draft_error_to_discrepancy(agent, &parse_err);
                            last_discrepancies = vec![disc.clone()];
                            last_reason = parse_err.to_string();
                            if attempt < max_attempts {
                                current_prompt =
                                    build_repair_prompt(&base_prompt, Some(&payload), &[disc])
                                        .map_err(|err| {
                                            AgentRunError::Failed(AgentFailureDiagnostic {
                                                agent,
                                                attempts: attempt,
                                                reason: err.to_string(),
                                                discrepancies: last_discrepancies.clone(),
                                            })
                                        })?;
                                continue;
                            }
                        }
                    }
                }
                SingleInvokeOutcome::InvalidOutput { reason } => {
                    let disc = GroundingDiscrepancy::MalformedSchemaOutput {
                        reason: reason.clone(),
                    };
                    last_discrepancies = vec![disc.clone()];
                    last_reason = format!("malformed structured output from model: {reason}");
                    if attempt < max_attempts {
                        current_prompt =
                            build_repair_prompt(&base_prompt, None, &[disc]).map_err(|err| {
                                AgentRunError::Failed(AgentFailureDiagnostic {
                                    agent,
                                    attempts: attempt,
                                    reason: err.to_string(),
                                    discrepancies: last_discrepancies.clone(),
                                })
                            })?;
                        continue;
                    }
                }
                SingleInvokeOutcome::NonRetryableFailure { reason } => {
                    return Err(AgentRunError::Failed(AgentFailureDiagnostic {
                        agent,
                        attempts: attempt,
                        reason,
                        discrepancies: Vec::new(),
                    }));
                }
            }
        }

        Err(AgentRunError::Failed(AgentFailureDiagnostic {
            agent,
            attempts: max_attempts,
            reason: last_reason,
            discrepancies: last_discrepancies,
        }))
    }

    async fn run_chief(
        &self,
        request: &LiveNightWireRequest,
        dispatches: &[DispatchDraft],
        conflict_ledger: &ConflictLedgerReport,
        authority: &GroundingAuthority,
        portfolio_ctx: Option<&AuthorizedPortfolioPromptContext<'_>>,
        base_access: &LiveAccessContext,
    ) -> Result<(LedeDraft, LiveAgentExecutionReceipt), AgentRunError> {
        let agent = NightWireAgent::Atlas;
        let base_prompt = build_chief_prompt(
            &request.user_prompt,
            request.mandate,
            dispatches,
            &request.observations,
            conflict_ledger,
            portfolio_ctx,
        )
        .map_err(|err| {
            AgentRunError::Failed(AgentFailureDiagnostic {
                agent,
                attempts: 0,
                reason: err.to_string(),
                discrepancies: Vec::new(),
            })
        })?;

        let contains_private =
            portfolio_ctx.is_some() || dispatches.iter().any(|d| d.contains_private_portfolio);
        let source_binding_id = portfolio_ctx
            .map(|p| p.service_binding_id.to_string())
            .or_else(|| dispatches.iter().find_map(|d| d.source_binding_id.clone()));

        let max_attempts = 1 + self.config.max_repair_retries;
        let mut current_prompt = base_prompt.clone();
        let mut last_discrepancies: Vec<GroundingDiscrepancy> = Vec::new();
        let mut last_reason = String::new();
        let mut total_tokens = 0_u64;
        let mut total_elapsed = 0_u64;

        for attempt in 1..=max_attempts {
            self.barrier
                .check_pre_execution(base_access)
                .map_err(|denied| AgentRunError::Revoked {
                    stage: denied.stage,
                    reason: denied.reason,
                })?;

            let run_id = make_run_id(&request.turn_id, agent, attempt)?;
            let exec = self
                .invoke_adapter_once(&current_prompt, request, &run_id, base_access)
                .await?;
            total_tokens = total_tokens.saturating_add(exec.tokens_used);
            total_elapsed = total_elapsed.saturating_add(exec.elapsed_ms);

            self.barrier
                .check_pre_delivery(base_access)
                .map_err(|denied| AgentRunError::Revoked {
                    stage: denied.stage,
                    reason: denied.reason,
                })?;

            match exec.outcome {
                SingleInvokeOutcome::Payload {
                    payload,
                    actual_model,
                } => {
                    match parse_lede_draft_from_contribution(
                        &payload,
                        contains_private,
                        source_binding_id.clone(),
                    ) {
                        Ok(draft) => {
                            let report = validate_lede_draft(&draft, authority, dispatches);
                            if report.passed {
                                return Ok((
                                    draft,
                                    LiveAgentExecutionReceipt {
                                        agent,
                                        run_id: run_id.as_str().to_string(),
                                        attempts: attempt,
                                        repair_retry_used: attempt > 1,
                                        selected_model: self.model_selection.model_id().to_string(),
                                        actual_model,
                                        tokens_used: total_tokens,
                                        elapsed_ms: total_elapsed,
                                        grounding_report: report,
                                    },
                                ));
                            }
                            last_discrepancies = report.discrepancies.clone();
                            last_reason = format!(
                                "ATLAS Chief draft failed grounding with {} discrepancy(ies)",
                                report.discrepancies.len()
                            );
                            if attempt < max_attempts {
                                current_prompt = build_repair_prompt(
                                    &base_prompt,
                                    Some(&payload),
                                    &report.discrepancies,
                                )
                                .map_err(|err| {
                                    AgentRunError::Failed(AgentFailureDiagnostic {
                                        agent,
                                        attempts: attempt,
                                        reason: err.to_string(),
                                        discrepancies: last_discrepancies.clone(),
                                    })
                                })?;
                                continue;
                            }
                        }
                        Err(parse_err) => {
                            let disc = draft_error_to_discrepancy(agent, &parse_err);
                            last_discrepancies = vec![disc.clone()];
                            last_reason = parse_err.to_string();
                            if attempt < max_attempts {
                                current_prompt =
                                    build_repair_prompt(&base_prompt, Some(&payload), &[disc])
                                        .map_err(|err| {
                                            AgentRunError::Failed(AgentFailureDiagnostic {
                                                agent,
                                                attempts: attempt,
                                                reason: err.to_string(),
                                                discrepancies: last_discrepancies.clone(),
                                            })
                                        })?;
                                continue;
                            }
                        }
                    }
                }
                SingleInvokeOutcome::InvalidOutput { reason } => {
                    let disc = GroundingDiscrepancy::MalformedSchemaOutput {
                        reason: reason.clone(),
                    };
                    last_discrepancies = vec![disc.clone()];
                    last_reason = format!("malformed structured output from ATLAS: {reason}");
                    if attempt < max_attempts {
                        current_prompt =
                            build_repair_prompt(&base_prompt, None, &[disc]).map_err(|err| {
                                AgentRunError::Failed(AgentFailureDiagnostic {
                                    agent,
                                    attempts: attempt,
                                    reason: err.to_string(),
                                    discrepancies: last_discrepancies.clone(),
                                })
                            })?;
                        continue;
                    }
                }
                SingleInvokeOutcome::NonRetryableFailure { reason } => {
                    return Err(AgentRunError::Failed(AgentFailureDiagnostic {
                        agent,
                        attempts: attempt,
                        reason,
                        discrepancies: Vec::new(),
                    }));
                }
            }
        }

        Err(AgentRunError::Failed(AgentFailureDiagnostic {
            agent,
            attempts: max_attempts,
            reason: last_reason,
            discrepancies: last_discrepancies,
        }))
    }

    async fn invoke_adapter_once(
        &self,
        prompt: &VersionedPrompt,
        request: &LiveNightWireRequest,
        run_id: &BotRunId,
        access: &LiveAccessContext,
    ) -> Result<SingleInvokeResult, AgentRunError> {
        let processing_policy = ProcessingPolicy::local_only(&self.config.local_endpoint_id)
            .map_err(|err| {
                AgentRunError::Failed(AgentFailureDiagnostic {
                    agent: prompt.agent,
                    attempts: 1,
                    reason: err.to_string(),
                    discrepancies: Vec::new(),
                })
            })?;

        let bot_def = BotDefinition::new(
            access.acting_bot_id.clone(),
            BotVersion::initial(),
            &request.owner_principal,
            BotDefinitionSpec {
                role: prompt.agent.specialty().to_string(),
                instructions: prompt.system_instructions.clone(),
                harness: self.harness_id.clone(),
                model_selection: self.model_selection.clone(),
                declared_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
                required_tools: BTreeSet::new(),
                supported_output_types: BTreeSet::from([prompt.output_type]),
                processing_policy,
            },
        )
        .map_err(|err| {
            AgentRunError::Failed(AgentFailureDiagnostic {
                agent: prompt.agent,
                attempts: 1,
                reason: err.to_string(),
                discrepancies: Vec::new(),
            })
        })?;

        let budget_ms = u64::try_from(self.config.per_agent_timeout.as_millis())
            .unwrap_or(MAX_RUN_TIME_BUDGET_MS)
            .min(MAX_RUN_TIME_BUDGET_MS);
        let budget = TurnBudget::new(budget_ms, self.config.per_agent_token_budget, 0, 0).map_err(
            |err| {
                AgentRunError::Failed(AgentFailureDiagnostic {
                    agent: prompt.agent,
                    attempts: 1,
                    reason: err.to_string(),
                    discrepancies: Vec::new(),
                })
            },
        )?;

        let policy_revision = Revision::new(request.policy_version).map_err(|err| {
            AgentRunError::Failed(AgentFailureDiagnostic {
                agent: prompt.agent,
                attempts: 1,
                reason: err.to_string(),
                discrepancies: Vec::new(),
            })
        })?;

        let harness_req = HarnessExecutionRequest {
            run_id: run_id.clone(),
            turn_id: request.turn_id.clone(),
            execution_generation: request.execution_generation,
            bot_definition: bot_def,
            requested_destination: self.config.requested_destination.clone(),
            disclosure_authorization: self.config.external_disclosure_authorization.clone(),
            disclosure_data_scope: self.config.external_disclosure_data_scope.clone(),
            active_policy_revision: policy_revision,
            approval_bindings: Vec::new(),
            restrictions: ExecutionRestrictions::privileged_default(),
            budget,
            prompt_payload: prompt.user_payload.clone(),
            expected_output_type: prompt.output_type,
        };

        let mut handle = match self.adapter.start(harness_req).await {
            Ok(h) => h,
            Err(start_err) => {
                let reason = format_start_error(start_err);
                return Ok(SingleInvokeResult {
                    tokens_used: 0,
                    elapsed_ms: 0,
                    outcome: SingleInvokeOutcome::NonRetryableFailure { reason },
                });
            }
        };

        // Drain public events while awaiting terminal outcome so channel never backpressures.
        let drain_task = tokio::spawn(async move { while handle.events.recv().await.is_some() {} });
        let outcome = handle.outcome.wait().await;
        let _ = drain_task.await;

        // Enforce R003 no silent harness/model substitution invariant.
        if let Err(sub_err) = outcome.validate_no_silent_substitution() {
            return Ok(SingleInvokeResult {
                tokens_used: outcome.usage.tokens_used,
                elapsed_ms: outcome.usage.elapsed_ms,
                outcome: SingleInvokeOutcome::NonRetryableFailure {
                    reason: sub_err.to_string(),
                },
            });
        }

        let mapped = match outcome.detail {
            TerminalOutcomeDetail::Completed { payload, .. } => {
                let actual_model = outcome
                    .versions
                    .actual_model
                    .map(|m| m.model_id().to_string())
                    .unwrap_or_else(|| self.model_selection.model_id().to_string());
                SingleInvokeOutcome::Payload {
                    payload,
                    actual_model,
                }
            }
            TerminalOutcomeDetail::InvalidOutput { reason } => {
                SingleInvokeOutcome::InvalidOutput { reason }
            }
            TerminalOutcomeDetail::ProviderFailure { code, message, .. } => {
                SingleInvokeOutcome::NonRetryableFailure {
                    reason: format!("provider failure ({code}): {message}"),
                }
            }
            TerminalOutcomeDetail::AuthorizationDenied { reason, message } => {
                SingleInvokeOutcome::NonRetryableFailure {
                    reason: format!("authorization denied ({reason}): {message}"),
                }
            }
            TerminalOutcomeDetail::UnavailableSelection { reason, .. } => {
                SingleInvokeOutcome::NonRetryableFailure {
                    reason: format!("unavailable model/harness selection: {reason}"),
                }
            }
            TerminalOutcomeDetail::Cancelled { reason } => {
                SingleInvokeOutcome::NonRetryableFailure {
                    reason: format!("cancelled: {reason}"),
                }
            }
            TerminalOutcomeDetail::TimedOut { budget_ms } => {
                SingleInvokeOutcome::NonRetryableFailure {
                    reason: format!("timed out after {budget_ms}ms"),
                }
            }
        };

        Ok(SingleInvokeResult {
            tokens_used: outcome.usage.tokens_used,
            elapsed_ms: outcome.usage.elapsed_ms,
            outcome: mapped,
        })
    }
}

enum AgentRunError {
    Revoked {
        stage: ReauthorizationStage,
        reason: RuntimeRevocationReason,
    },
    Failed(AgentFailureDiagnostic),
}

struct SingleInvokeResult {
    tokens_used: u64,
    elapsed_ms: u64,
    outcome: SingleInvokeOutcome,
}

enum SingleInvokeOutcome {
    Payload {
        payload: Value,
        actual_model: String,
    },
    InvalidOutput {
        reason: String,
    },
    NonRetryableFailure {
        reason: String,
    },
}

fn format_start_error(err: HarnessStartError) -> String {
    err.to_string()
}

fn bot_id_for_agent(agent: NightWireAgent) -> Result<BotId, OrchestrationError> {
    let raw = format!("bot_nw_{}", agent.callsign().to_ascii_lowercase());
    BotId::parse(&raw).map_err(|_| OrchestrationError::InvalidConfig {
        reason: format!("failed to parse bot_id {raw:?}"),
    })
}

fn make_run_id(
    turn_id: &TurnId,
    agent: NightWireAgent,
    attempt: u8,
) -> Result<BotRunId, AgentRunError> {
    let raw = format!(
        "run_{}_{}_a{}",
        turn_id.as_str(),
        agent.callsign().to_ascii_lowercase(),
        attempt
    );
    BotRunId::parse(&raw).map_err(|err| {
        AgentRunError::Failed(AgentFailureDiagnostic {
            agent,
            attempts: attempt,
            reason: format!("invalid run_id {raw:?}: {err}"),
            discrepancies: Vec::new(),
        })
    })
}

fn draft_error_to_discrepancy(
    _agent: NightWireAgent,
    err: &PromptDraftError,
) -> GroundingDiscrepancy {
    match err {
        PromptDraftError::ForbiddenDraftContent { field } => {
            GroundingDiscrepancy::SensitiveContentMarker {
                field: (*field).to_string(),
            }
        }
        other => GroundingDiscrepancy::MalformedSchemaOutput {
            reason: other.to_string(),
        },
    }
}

fn check_required_sources(
    observations: &LiveObservationBatch,
    required: &[LiveProviderKind],
    has_portfolio: bool,
) -> Vec<String> {
    let mut missing = Vec::new();
    for kind in required {
        let available = match kind {
            LiveProviderKind::LocalPortfolio => has_portfolio,
            LiveProviderKind::MarketQuotes => observations.quotes.iter().any(|e| {
                e.freshness_status != EvidenceFreshnessStatus::Unavailable && e.payload.is_some()
            }),
            LiveProviderKind::MacroFred => observations.macro_series.iter().any(|e| {
                e.freshness_status != EvidenceFreshnessStatus::Unavailable && e.payload.is_some()
            }),
            LiveProviderKind::SecEdgar => {
                observations.sec_filings.iter().any(|e| {
                    e.freshness_status != EvidenceFreshnessStatus::Unavailable
                        && e.payload.is_some()
                }) || observations.consensus_estimates.iter().any(|e| {
                    e.freshness_status != EvidenceFreshnessStatus::Unavailable
                        && e.payload.is_some()
                })
            }
            LiveProviderKind::LocalAnvil => true,
        };
        if !available {
            missing.push(format!("{kind:?}"));
        }
    }
    missing
}

fn collect_cached_evidence_ids(observations: &LiveObservationBatch) -> Vec<String> {
    let mut ids = Vec::new();
    for env in &observations.quotes {
        if env.cache_status == EvidenceCacheStatus::CacheHit {
            ids.push(env.evidence_id.clone());
        }
    }
    for env in &observations.ohlcv {
        if env.cache_status == EvidenceCacheStatus::CacheHit {
            ids.push(env.evidence_id.clone());
        }
    }
    for env in &observations.macro_series {
        if env.cache_status == EvidenceCacheStatus::CacheHit {
            ids.push(env.evidence_id.clone());
        }
    }
    for env in &observations.sec_filings {
        if env.cache_status == EvidenceCacheStatus::CacheHit {
            ids.push(env.evidence_id.clone());
        }
    }
    for env in &observations.consensus_estimates {
        if env.cache_status == EvidenceCacheStatus::CacheHit {
            ids.push(env.evidence_id.clone());
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

fn mark_fresh_envelopes_as_reused_cache(observations: &mut LiveObservationBatch) {
    for env in &mut observations.quotes {
        if env.freshness_status == EvidenceFreshnessStatus::Fresh && env.payload.is_some() {
            env.cache_status = EvidenceCacheStatus::CacheHit;
        }
    }
    for env in &mut observations.ohlcv {
        if env.freshness_status == EvidenceFreshnessStatus::Fresh && env.payload.is_some() {
            env.cache_status = EvidenceCacheStatus::CacheHit;
        }
    }
    for env in &mut observations.macro_series {
        if env.freshness_status == EvidenceFreshnessStatus::Fresh && env.payload.is_some() {
            env.cache_status = EvidenceCacheStatus::CacheHit;
        }
    }
    for env in &mut observations.sec_filings {
        if env.freshness_status == EvidenceFreshnessStatus::Fresh && env.payload.is_some() {
            env.cache_status = EvidenceCacheStatus::CacheHit;
        }
    }
    for env in &mut observations.consensus_estimates {
        if env.freshness_status == EvidenceFreshnessStatus::Fresh && env.payload.is_some() {
            env.cache_status = EvidenceCacheStatus::CacheHit;
        }
    }
}

fn deterministic_briefing_id(
    room_id: &str,
    turn_id: &str,
    mandate: MandateConfig,
    now: DateTime<Utc>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(room_id.as_bytes());
    hasher.update(b"|");
    hasher.update(turn_id.as_bytes());
    hasher.update(b"|");
    hasher.update(mandate.risk_band.value().as_bytes());
    hasher.update(b"|");
    hasher.update(mandate.horizon.value().as_bytes());
    hasher.update(b"|");
    hasher.update(mandate.coverage.value().as_bytes());
    hasher.update(b"|");
    hasher.update(now.to_rfc3339().as_bytes());
    let digest = hex_lower(&hasher.finalize());
    format!("brief_live_{}", &digest[..16])
}
