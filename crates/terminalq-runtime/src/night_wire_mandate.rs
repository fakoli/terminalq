//! Atomic versioned Night Wire mandate persistence and re-briefing coordinator.
//!
//! Persists versioned `MandateArtifact`, `BookArtifact`, `BriefingArtifact`,
//! `VerdictArtifact`, `LedgerArtifact`, and attributed dispatches atomically
//! over `terminalq-store`'s serialized `AtomicMutationStore` (`BEGIN IMMEDIATE`
//! SQLite transactions).
//!
//! Invariants enforced (PRD R008, R009, D001–D008):
//! - Fail-closed request validation against `terminalq-finance`'s server
//!   vocabulary (`RiskBand`, `Horizon`, `Coverage`) and contract identifiers.
//! - Principal-scoped `idempotency_key` replay returns the exact original
//!   committed `MandateUpdateResult` without creating duplicate versions;
//!   reusing a key with different input fails closed with `409`
//!   `MandateConflictProblem` (`conflicting_idempotency_key`).
//! - Optimistic concurrency (`expected_revision`) fails closed with `409`
//!   `MandateConflictProblem` (`stale_revision`) without altering committed
//!   state; unguarded concurrent callers retry cleanly against the latest room
//!   revision to prevent torn version chains.
//! - No-op mandate saves (`risk_band`, `horizon`, and `coverage` unchanged from
//!   the active mandate) create zero new versions, zero re-brief work, and zero
//!   durable events (`changed: false`, `rebrief_status: "unchanged"`).
//! - Effective mandate changes atomically persist a new `MandateArtifact`
//!   (`version + 1`, `status: "current"`), mark prior active artifacts
//!   `superseded` without overwriting or deleting history, publish linked
//!   re-briefing artifacts (`BriefingArtifact.version = prior + 1`,
//!   `supersedes: Some(prior_id)`), and emit ordered `mandate.updated`,
//!   `artifact.published`, and `contribution.created` durable events in one
//!   transaction.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_finance::{
    AssetClass, CapStatusKind, Coverage, Horizon, MandateConfig, MandateOptions,
    RebriefBriefingFields, RebriefComparisonMetadata, RebriefComparisonSummary, RiskBand,
    TargetMix, apply_cap_policy, compute_demo_megacap_cluster, compute_portfolio_drift,
    compute_rebrief_comparison_summary, format_signed_pts, format_tenths_pct, value_demo_book,
};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent, RoomResourceState,
    UpdateResourceMutation,
};

use crate::night_wire::{
    BriefingArtifact, DurableDissentItem, EvidenceArtifact, PrincipalAttribution,
};

/// Durable idempotency operation identifier for `PATCH /api/v1/rooms/{room_id}/mandate`.
pub const MANDATE_UPDATE_OPERATION: &str = "night_wire.update_mandate";
/// Durable idempotency operation identifier for initial Night Wire mandate seeding.
pub const MANDATE_SEED_OPERATION: &str = "night_wire.seed_mandate";
/// RFC 9457 problem type URI for HTTP `409 MandateConflictProblem`.
pub const MANDATE_CONFLICT_TYPE: &str = "https://terminalq.local/problems/mandate-conflict";
/// RFC 9457 problem title for HTTP `409 MandateConflictProblem`.
pub const MANDATE_CONFLICT_TITLE: &str = "Conflict";
/// RFC 9457 safe detail string for HTTP `409 MandateConflictProblem`.
pub const MANDATE_CONFLICT_DETAIL: &str =
    "The mandate update could not be accepted because of a conflict.";
/// Deterministic default capture timestamp for offline synthetic mandate runs.
pub const DEFAULT_MANDATE_TIMESTAMP: &str = "2026-12-22T22:45:00Z";

const MAX_UNGUARDED_CAS_RETRIES: usize = 8;
const PROBE_RESOURCE_ID: &str = "mandate_nw_preflight";
const PROBE_EVENT_ID: &str = "evt_nw_preflight.0001";
const MAX_PROBLEM_INSTANCE_LEN: usize = 240;
const MAX_ROOM_ID_LEN: usize = MAX_PROBLEM_INSTANCE_LEN - "/api/v1/rooms//mandate".len();
static AUTO_IDEMPOTENCY_NONCE: AtomicU64 = AtomicU64::new(1);

/// Canonical RFC 9457 `instance` URI path for room mandate problem responses,
/// bounded to OpenAPI `Problem.instance` `maxLength: 240`.
pub fn mandate_problem_instance(room_id: &str) -> String {
    let candidate = format!("/api/v1/rooms/{room_id}/mandate");
    if candidate.chars().count() <= MAX_PROBLEM_INSTANCE_LEN {
        candidate
    } else {
        "/api/v1/rooms/mandate".to_string()
    }
}

/// Machine-readable RFC 9457 conflict code for `MandateConflictProblem`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MandateConflictCode {
    StaleRevision,
    ConflictingIdempotencyKey,
}

/// Exact RFC 9457 problem body matching `components.schemas.MandateConflictProblem` (HTTP `409`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MandateConflictProblem {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    pub detail: String,
    pub code: MandateConflictCode,
    pub instance: String,
}

impl MandateConflictProblem {
    pub fn new(code: MandateConflictCode, instance: impl Into<String>) -> Self {
        Self {
            problem_type: MANDATE_CONFLICT_TYPE.to_string(),
            title: MANDATE_CONFLICT_TITLE.to_string(),
            status: 409,
            detail: MANDATE_CONFLICT_DETAIL.to_string(),
            code,
            instance: instance.into(),
        }
    }
}

/// Field-level validation error suitable for HTTP `400 ValidationProblem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MandateValidationFieldError {
    pub field: String,
    pub code: String,
    pub message: String,
}

/// Controlled failures from Night Wire mandate persistence and re-briefing.
#[derive(Debug)]
pub enum MandateError {
    Validation(Vec<MandateValidationFieldError>),
    Conflict {
        code: MandateConflictCode,
        detail: String,
    },
    RoomNotFound,
    ActorNotRoomMember,
    CorruptState(String),
    Persistence(MutationError),
}

impl MandateError {
    /// Converts a conflict error into the exact RFC 9457 `409 MandateConflictProblem` payload.
    pub fn to_conflict_problem(
        &self,
        instance: impl Into<String>,
    ) -> Option<MandateConflictProblem> {
        match self {
            Self::Conflict { code, .. } => Some(MandateConflictProblem::new(*code, instance)),
            _ => None,
        }
    }
}

impl fmt::Display for MandateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(
                    formatter,
                    "mandate validation failed ({} error(s))",
                    errors.len()
                )
            }
            Self::Conflict { detail, .. } => formatter.write_str(detail),
            Self::RoomNotFound => formatter.write_str("room does not exist"),
            Self::ActorNotRoomMember => formatter.write_str("actor is not a room member"),
            Self::CorruptState(message) => write!(formatter, "corrupt mandate state: {message}"),
            Self::Persistence(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for MandateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Persistence(error) => Some(error),
            _ => None,
        }
    }
}

/// Status of the linked re-briefing reported in `MandateUpdateResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RebriefStatus {
    Queued,
    Completed,
    Unchanged,
}

/// Exact model for `components.schemas.MandateCap`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MandateCap {
    pub max_weight_pct: f64,
    pub cap_label: String,
    pub cap_status: String,
    pub cap_detail: String,
}

/// Exact model for `components.schemas.MandateTarget`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MandateTarget {
    pub target_id: String,
    pub label: String,
    pub target_pct: f64,
    pub target_display: String,
    pub status_label: String,
    pub detail: String,
}

/// Exact model for `components.schemas.MandateArtifact`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MandateArtifact {
    pub artifact_id: String,
    pub room_id: String,
    pub kind: String,
    pub revision: u64,
    pub created_at: String,
    pub mandate_text: String,
    pub risk_band: String,
    pub cap: MandateCap,
    pub targets: Vec<MandateTarget>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horizon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<MandateOptions>,
}

/// Exact response model for `components.schemas.MandateUpdateResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MandateUpdateResult {
    pub mandate: MandateArtifact,
    pub room_revision: u64,
    pub changed: bool,
    pub rebrief_status: RebriefStatus,
    #[serde(default)]
    pub superseded_artifact_id: Option<String>,
    #[serde(default)]
    pub briefing_artifact_id: Option<String>,
}

/// Full OpenAPI `components.schemas.MandateUpdateResult` wire payload carrying
/// the optional server-computed `RebriefComparisonSummary` (`v(N-1) -> vN`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MandateUpdateWithComparison {
    #[serde(flatten)]
    pub result: MandateUpdateResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<RebriefComparisonSummary>,
}

/// Exact model for `components.schemas.Position`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookPosition {
    pub position_id: String,
    pub symbol: String,
    pub name: String,
    pub weight_pct: f64,
    pub weight_display: String,
    pub market_value: f64,
    pub market_value_display: String,
    pub status_label: String,
    pub last_price: Option<f64>,
    pub last_display: String,
    pub change_pct: Option<f64>,
    pub change_display: String,
    pub cap_eligible: bool,
    pub flags: Vec<String>,
}

/// Exact model for `components.schemas.BookTotals`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookTotals {
    pub market_value: f64,
    pub market_value_display: String,
    pub position_count: usize,
}

/// Exact model for `components.schemas.BookCapStatus`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookCapStatusArtifact {
    pub status: String,
    pub text: String,
    pub symbol: Option<String>,
    pub weight_pct: Option<f64>,
    pub cap_pct: Option<f64>,
    pub over_pts: Option<f64>,
}

/// Exact model for `components.schemas.BookArtifact`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookArtifact {
    pub artifact_id: String,
    pub room_id: String,
    pub kind: String,
    pub revision: u64,
    pub created_at: String,
    pub as_of: String,
    pub positions: Vec<BookPosition>,
    pub totals: BookTotals,
    pub warnings: Vec<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_status: Option<BookCapStatusArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_mix_display: Option<String>,
}

/// Exact model for baseline `components.schemas.LedgerEntry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerEntry {
    pub entry_id: String,
    pub recorded_at: String,
    pub label: String,
    pub detail: String,
    pub status_label: String,
    pub amount: f64,
    pub amount_display: String,
}

/// Exact model for `components.schemas.ProvenanceLedgerEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceLedgerEntry {
    pub entry_id: String,
    pub tag: String,
    pub text: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<String>,
}

/// Exact model for `components.schemas.LedgerArtifact`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerArtifact {
    pub artifact_id: String,
    pub room_id: String,
    pub kind: String,
    pub revision: u64,
    pub created_at: String,
    pub entries: Vec<LedgerEntry>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_entries: Option<Vec<ProvenanceLedgerEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Exact enriched model for `components.schemas.VerdictArtifact`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebriefVerdictArtifact {
    pub artifact_id: String,
    pub room_id: String,
    pub kind: String,
    pub revision: u64,
    pub created_at: String,
    pub verdict: String,
    pub verdict_code: String,
    pub confidence_label: String,
    pub dissent: Vec<DurableDissentItem>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foot_note: Option<String>,
}

/// Exact enriched model for `components.schemas.Contribution`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebriefContribution {
    pub contribution_id: String,
    pub room_id: String,
    pub order: u64,
    pub author: PrincipalAttribution,
    pub kind: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub status: String,
    pub stance: Option<String>,
    pub revision: u64,
    pub created_at: String,
    pub evidence_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_contribution_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_display: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_non_null_optional_bool"
    )]
    pub dissent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_collapsed_thread: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_briefing_artifact_id: Option<String>,
}

/// Command input for `NightWireMandateCoordinator::update_mandate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MandateUpdateCommand {
    pub room_id: String,
    pub actor_principal_id: String,
    pub risk_band: Option<String>,
    pub horizon: Option<String>,
    pub coverage: Option<String>,
    pub expected_revision: Option<u64>,
    pub idempotency_key: Option<String>,
}

/// Versioned mandate record reconstructed from durable store state.
#[derive(Debug, Clone, PartialEq)]
pub struct MandateVersionRecord {
    pub version: u64,
    pub supersedes: Option<String>,
    pub mandate: MandateArtifact,
}

/// Complete durable Night Wire mandate and historical re-briefing view for a room.
#[derive(Debug, Clone, PartialEq)]
pub struct NightWireMandateRoomState {
    pub room_id: String,
    pub room_revision: u64,
    pub last_event_sequence: i64,
    pub mandates: Vec<MandateVersionRecord>,
    pub briefings: Vec<BriefingArtifact>,
    pub books: Vec<BookArtifact>,
    pub verdicts: Vec<RebriefVerdictArtifact>,
    pub ledgers: Vec<LedgerArtifact>,
    pub contributions: Vec<RebriefContribution>,
    pub evidence: Vec<EvidenceArtifact>,
}

impl NightWireMandateRoomState {
    /// Returns the currently active mandate record, if any has been persisted.
    pub fn current_mandate(&self) -> Option<&MandateVersionRecord> {
        self.mandates
            .iter()
            .rev()
            .find(|record| record.mandate.status == "current")
    }

    /// Returns the currently active briefing artifact, if any has been persisted.
    pub fn current_briefing(&self) -> Option<&BriefingArtifact> {
        self.briefings
            .iter()
            .rev()
            .find(|briefing| briefing.status == "current")
    }

    /// Returns the currently active book artifact, if any has been persisted.
    pub fn current_book(&self) -> Option<&BookArtifact> {
        self.books
            .iter()
            .rev()
            .find(|book| book.status == "current")
    }

    /// Returns the currently active verdict artifact, if any has been persisted.
    pub fn current_verdict(&self) -> Option<&RebriefVerdictArtifact> {
        self.verdicts
            .iter()
            .rev()
            .find(|verdict| verdict.status == "current")
    }

    /// Returns the currently active ledger artifact, if any has been persisted.
    pub fn current_ledger(&self) -> Option<&LedgerArtifact> {
        self.ledgers
            .iter()
            .rev()
            .find(|ledger| ledger.status == "current")
    }
}

/// Inputs supplied to a [`RebriefGenerator`] when committing a new mandate version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebriefContext {
    pub room_id: String,
    pub mandate: MandateConfig,
    pub mandate_version: u64,
    pub briefing_version: u64,
    pub prior_mandate_id: Option<String>,
    pub prior_briefing_id: Option<String>,
    pub next_contribution_order: u64,
    pub occurred_at: String,
    pub id_suffix: String,
}

/// Complete set of versioned artifacts and dispatches committed atomically for a mandate version.
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedRebriefBundle {
    pub mandate: MandateArtifact,
    pub book: BookArtifact,
    pub briefing: BriefingArtifact,
    pub verdict: RebriefVerdictArtifact,
    pub ledger: LedgerArtifact,
    pub contributions: Vec<RebriefContribution>,
    pub evidence: Vec<EvidenceArtifact>,
}

/// Pluggable deterministic generator for mandate re-briefing artifacts.
///
/// `T604` ships [`FinanceRebriefGenerator`] backed directly by `terminalq-finance`.
/// Downstream runtime tasks (`T605`) may plug in the full 3×3 scenario matrix
/// generator without modifying atomic persistence or conflict handling.
pub trait RebriefGenerator: fmt::Debug + Send + Sync {
    fn generate(&self, ctx: &RebriefContext) -> Result<GeneratedRebriefBundle, MandateError>;
}

/// Deterministic timestamp provider for mandate commits.
pub trait MandateClock: fmt::Debug + Send + Sync {
    fn now_utc(&self) -> String;
}

/// Fixed UTC clock used in deterministic synthetic runs and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedMandateClock {
    timestamp: String,
}

impl FixedMandateClock {
    pub fn new(timestamp: impl Into<String>) -> Result<Self, MandateError> {
        let timestamp = timestamp.into();
        validate_utc_timestamp(&timestamp)?;
        Ok(Self { timestamp })
    }
}

impl Default for FixedMandateClock {
    fn default() -> Self {
        Self {
            timestamp: DEFAULT_MANDATE_TIMESTAMP.to_string(),
        }
    }
}

impl MandateClock for FixedMandateClock {
    fn now_utc(&self) -> String {
        self.timestamp.clone()
    }
}

/// Default deterministic Night Wire re-brief generator powered by `terminalq-finance`.
#[derive(Debug, Default, Clone)]
pub struct FinanceRebriefGenerator;

impl RebriefGenerator for FinanceRebriefGenerator {
    fn generate(&self, ctx: &RebriefContext) -> Result<GeneratedRebriefBundle, MandateError> {
        let mut portfolio = value_demo_book();
        let cap_eval = apply_cap_policy(&mut portfolio, ctx.mandate.risk_band)
            .map_err(|error| MandateError::CorruptState(error.to_string()))?;
        let drift = compute_portfolio_drift(&portfolio, TargetMix::demo_default())
            .map_err(|error| MandateError::CorruptState(error.to_string()))?;
        let megacap = compute_demo_megacap_cluster(&portfolio);

        let mandate_id = format!("mandate_nw_{}", ctx.id_suffix);
        let book_id = format!("book_nw_{}", ctx.id_suffix);
        let brief_id = format!("brief_nw_{}", ctx.id_suffix);
        let verdict_id = format!("verdict_nw_{}", ctx.id_suffix);
        let ledger_id = format!("ledger_nw_{}", ctx.id_suffix);

        let evd_positions_id = format!("evd_local_positions_{}", ctx.id_suffix);
        let evd_quote_id = format!("evd_finnhub_quote_{}", ctx.id_suffix);
        let evd_consensus_id = format!("evd_finnhub_consensus_{}", ctx.id_suffix);
        let evd_fred_id = format!("evd_fred_dgs10_{}", ctx.id_suffix);
        let evd_sec_id = format!("evd_sec_10k_{}", ctx.id_suffix);

        let cap_status_detail = cap_eval
            .book_cap_status
            .as_ref()
            .map(|status| status.text.clone())
            .unwrap_or_else(|| "No cap-eligible holdings evaluated.".to_string());
        let mandate_cap_status = cap_eval
            .book_cap_status
            .as_ref()
            .map(|status| status.status.mandate_cap_status())
            .unwrap_or("not_evaluated")
            .to_string();

        let mandate = build_mandate_artifact(
            &mandate_id,
            &ctx.room_id,
            ctx.mandate,
            &ctx.occurred_at,
            &mandate_cap_status,
            &cap_status_detail,
            &drift,
        );

        let positions: Vec<BookPosition> = portfolio
            .holdings
            .iter()
            .map(|holding| {
                let status_label = if holding.flags.iter().any(|flag| flag == "cap") {
                    "Over cap".to_string()
                } else {
                    match holding.asset_class {
                        AssetClass::SingleNameEquity => "Within cap".to_string(),
                        AssetClass::BroadMarketEtf => "Broad ETF".to_string(),
                        AssetClass::FixedIncomeEtf => "Fixed income".to_string(),
                        AssetClass::Cash => "Cash".to_string(),
                    }
                };
                BookPosition {
                    position_id: format!("pos_{}_001", holding.symbol.to_ascii_lowercase()),
                    symbol: holding.symbol.clone(),
                    name: holding.name.clone(),
                    weight_pct: holding.weight_pct,
                    weight_display: holding.weight_display.clone(),
                    market_value: holding.market_value,
                    market_value_display: holding.market_value_display.clone(),
                    status_label,
                    last_price: holding.last_price,
                    last_display: holding.last_display.clone(),
                    change_pct: holding.change_pct,
                    change_display: holding.change_display.clone(),
                    cap_eligible: holding.cap_eligible,
                    flags: holding.flags.clone(),
                }
            })
            .collect();

        let book_cap_status = cap_eval.book_cap_status.as_ref().map(|status| {
            let kind = match status.status {
                CapStatusKind::Over => "over",
                CapStatusKind::Inside => "inside",
            };
            BookCapStatusArtifact {
                status: kind.to_string(),
                text: status.text.clone(),
                symbol: Some(status.symbol.clone()),
                weight_pct: Some(status.weight_pct),
                cap_pct: Some(f64::from(status.cap_pct)),
                over_pts: Some(status.over_pts),
            }
        });

        let book = BookArtifact {
            artifact_id: book_id,
            room_id: ctx.room_id.clone(),
            kind: "book".to_string(),
            revision: 1,
            created_at: ctx.occurred_at.clone(),
            as_of: portfolio.as_of.clone(),
            positions,
            totals: BookTotals {
                market_value: portfolio.total_value,
                market_value_display: portfolio.total_value_display.clone(),
                position_count: portfolio.holdings.len(),
            },
            warnings: Vec::new(),
            status: "current".to_string(),
            cap_status: book_cap_status,
            target_mix_display: Some(drift.target_mix_display.clone()),
        };

        let primary_breach = cap_eval.primary_breach.as_ref();
        let move_summary = primary_breach
            .map(|breach| breach.trim_move_summary.clone())
            .unwrap_or_else(|| format!("within cap · cap {}%", ctx.mandate.cap_pct()));

        let (stance_label, verdict_code, window_label, title, lede) = match ctx.mandate.risk_band {
            RiskBand::Conservative => (
                "CAP NOW",
                "cap_now",
                "before 06 Jan print",
                "Bring AAPL back to the 10% cap before the earnings print.",
                format!(
                    "Under {}, AAPL at 22.1% is 12.1 pts above the 10% single-name cap ({move_summary}), while MSFT at 14.9% is a secondary breach (+4.9 pts). Megacap exposure totals {}. Trim to mandate before the 06 Jan print.",
                    ctx.mandate.summary(),
                    megacap.breakdown_display
                ),
            ),
            RiskBand::Balanced => (
                "HOLD & TRIM",
                "hold_and_trim",
                "into strength, before 06 Jan",
                "The position is the risk; the print is only the trigger.",
                format!(
                    "Under {}, AAPL at 22.1% is 7.1 pts over the 15% single-name cap ({move_summary}) with megacap cluster weight at {}. Trim back to cap into strength before 06 Jan while keeping the long thesis.",
                    ctx.mandate.summary(),
                    megacap.breakdown_display
                ),
            ),
            RiskBand::Active => (
                "HOLD THROUGH",
                "hold_through",
                "re-check 07 Jan",
                "Inside forced-trim tolerance; hold through the print and re-check.",
                format!(
                    "Under {}, AAPL at 22.1% sits 0.1 pts over the 22% cap (within the 0.5 pt forced-trim tolerance: {move_summary}). Megacap exposure is {}; hold through the print and re-check on 07 Jan.",
                    ctx.mandate.summary(),
                    megacap.breakdown_display
                ),
            ),
        };

        let evidence = vec![
            EvidenceArtifact {
                evidence_id: evd_positions_id.clone(),
                room_id: ctx.room_id.clone(),
                source_name: "LOCAL · POSITIONS".to_string(),
                source_kind: "portfolio".to_string(),
                title: "Portfolio holdings snapshot".to_string(),
                locator: "synthetic://positions/2026-12-22-close".to_string(),
                excerpt: format!(
                    "Total book {} across {} holdings; {} ({})",
                    portfolio.total_value_display,
                    portfolio.holdings.len(),
                    cap_status_detail,
                    megacap.breakdown_display
                ),
                observation_time: portfolio.as_of.clone(),
                retrieved_at: ctx.occurred_at.clone(),
            },
            EvidenceArtifact {
                evidence_id: evd_quote_id.clone(),
                room_id: ctx.room_id.clone(),
                source_name: "FINNHUB · QUOTE".to_string(),
                source_kind: "market_data".to_string(),
                title: "AAPL quote".to_string(),
                locator: "synthetic://finnhub/quote/AAPL".to_string(),
                excerpt: "AAPL last 224.18 (+0.84%); quote stamped 21:59 UTC.".to_string(),
                observation_time: "2026-12-22T21:59:00Z".to_string(),
                retrieved_at: ctx.occurred_at.clone(),
            },
            EvidenceArtifact {
                evidence_id: evd_consensus_id.clone(),
                room_id: ctx.room_id.clone(),
                source_name: "FINNHUB · CONSENSUS".to_string(),
                source_kind: "market_data".to_string(),
                title: "AAPL EPS consensus comparison".to_string(),
                locator: "synthetic://finnhub/consensus/AAPL".to_string(),
                excerpt: "Two providers returned EPS estimates differing by $0.04 (flagged)."
                    .to_string(),
                observation_time: "2026-12-22T21:59:00Z".to_string(),
                retrieved_at: ctx.occurred_at.clone(),
            },
            EvidenceArtifact {
                evidence_id: evd_fred_id.clone(),
                room_id: ctx.room_id.clone(),
                source_name: "FRED · DGS10".to_string(),
                source_kind: "market_data".to_string(),
                title: "10-year Treasury yield".to_string(),
                locator: "synthetic://fred/series/DGS10".to_string(),
                excerpt: "10-year Treasury 4.02% (−8 bp w/w) supporting valuation discipline."
                    .to_string(),
                observation_time: "2026-12-19T21:00:00Z".to_string(),
                retrieved_at: ctx.occurred_at.clone(),
            },
            EvidenceArtifact {
                evidence_id: evd_sec_id.clone(),
                room_id: ctx.room_id.clone(),
                source_name: "SEC · 10-K FY2025".to_string(),
                source_kind: "filing".to_string(),
                title: "Apple Inc. Form 10-K FY2025".to_string(),
                locator: "synthetic://sec/edgar/0000320193-25-000121".to_string(),
                excerpt: "Services 24.1% of FY2025 revenue (+12.4% YoY); p.14 supply-chain note."
                    .to_string(),
                observation_time: "2025-11-01T00:00:00Z".to_string(),
                retrieved_at: ctx.occurred_at.clone(),
            },
        ];

        // Conflict-first provenance ledger: every `status == "flag"` row placed in indices 0..3.
        let mut provenance_entries = Vec::new();
        for (idx, secondary) in cap_eval.secondary_breaches.iter().enumerate() {
            provenance_entries.push(ProvenanceLedgerEntry {
                entry_id: format!(
                    "prov_cap_{}_{}_{}",
                    secondary.symbol.to_ascii_lowercase(),
                    idx + 1,
                    ctx.id_suffix
                ),
                tag: "CAP".to_string(),
                text: format!(
                    "{} {} ({} over {}% cap)",
                    secondary.symbol,
                    format_tenths_pct(secondary.weight_tenths_pct),
                    secondary.over_pts_display,
                    secondary.cap_pct
                ),
                status: "flag".to_string(),
                recorded_at: Some(ctx.occurred_at.clone()),
                evidence_ids: vec![evd_positions_id.clone()],
            });
        }
        provenance_entries.push(ProvenanceLedgerEntry {
            entry_id: format!("prov_finnhub_conflict_{}", ctx.id_suffix),
            tag: "FINNHUB".to_string(),
            text: "EPS differs $0.04".to_string(),
            status: "flag".to_string(),
            recorded_at: Some("2026-12-22T21:59:00Z".to_string()),
            evidence_ids: vec![evd_consensus_id.clone()],
        });
        provenance_entries.push(ProvenanceLedgerEntry {
            entry_id: format!("prov_local_positions_{}", ctx.id_suffix),
            tag: "LOCAL".to_string(),
            text: "positions · 22 Dec close".to_string(),
            status: "ok".to_string(),
            recorded_at: Some(portfolio.as_of.clone()),
            evidence_ids: vec![evd_positions_id.clone()],
        });
        provenance_entries.push(ProvenanceLedgerEntry {
            entry_id: format!("prov_finnhub_quotes_{}", ctx.id_suffix),
            tag: "FINNHUB".to_string(),
            text: "quotes · 21:59 UTC".to_string(),
            status: "ok".to_string(),
            recorded_at: Some("2026-12-22T21:59:00Z".to_string()),
            evidence_ids: vec![evd_quote_id.clone()],
        });
        provenance_entries.push(ProvenanceLedgerEntry {
            entry_id: format!("prov_sec_10k_{}", ctx.id_suffix),
            tag: "SEC".to_string(),
            text: "10-K FY2025 · filing 0000320193".to_string(),
            status: "ok".to_string(),
            recorded_at: Some("2025-11-01T00:00:00Z".to_string()),
            evidence_ids: vec![evd_sec_id.clone()],
        });
        let conflict_count = provenance_entries
            .iter()
            .filter(|entry| entry.status == "flag")
            .count();

        let ledger = LedgerArtifact {
            artifact_id: ledger_id,
            room_id: ctx.room_id.clone(),
            kind: "ledger".to_string(),
            revision: 1,
            created_at: ctx.occurred_at.clone(),
            entries: Vec::new(),
            status: "current".to_string(),
            source_count: Some(12),
            conflict_count: Some(conflict_count),
            provenance_entries: Some(provenance_entries),
            note: Some("Synthetic demo · not advice.".to_string()),
        };

        let base_order = ctx.next_contribution_order.max(1);
        let contributions = vec![
            RebriefContribution {
                contribution_id: format!("ctb_mara_{}", ctx.id_suffix),
                room_id: ctx.room_id.clone(),
                order: base_order,
                author: bot_author("prn_mara_bot", "Mara", "@macro"),
                kind: "dispatch".to_string(),
                title: format!(
                    "Macro backdrop for {} ({} horizon).",
                    ctx.mandate.coverage.label(),
                    ctx.mandate.horizon.label()
                ),
                summary: format!(
                    "10Y at 4.02%; equity weight {} vs {}% target ({}).",
                    format_tenths_pct(drift.equity_tenths_pct),
                    drift.target_mix.equity_pct,
                    drift.equity_drift_display
                ),
                body: format!(
                    "Under {} coverage and a {} horizon, rates remain benign at 4.02%, leaving single-name sizing and {} equity drift ({}) as the main levers.",
                    ctx.mandate.coverage.label(),
                    ctx.mandate.horizon.label(),
                    drift.equity_drift_display,
                    drift.approx_transfer_display
                ),
                status: "filed".to_string(),
                stance: Some("supports".to_string()),
                revision: 1,
                created_at: ctx.occurred_at.clone(),
                evidence_ids: vec![evd_fred_id.clone()],
                linked_contribution_ids: Vec::new(),
                latency_ms: Some(14_000),
                latency_display: Some("14s".to_string()),
                dissent: Some(false),
                query: Some(format!(
                    "provider: fred · coverage: {} · horizon: {}",
                    ctx.mandate.coverage.value(),
                    ctx.mandate.horizon.value()
                )),
                in_collapsed_thread: Some(true),
                linked_briefing_artifact_id: None,
            },
            RebriefContribution {
                contribution_id: format!("ctb_vigil_{}", ctx.id_suffix),
                room_id: ctx.room_id.clone(),
                order: base_order + 1,
                author: bot_author("prn_vigil_bot", "Vigil", "@risk"),
                kind: "dispatch".to_string(),
                title: format!(
                    "Single-name cap audit under {} ({}% cap).",
                    ctx.mandate.risk_band.label(),
                    ctx.mandate.cap_pct()
                ),
                summary: format!("{cap_status_detail}; megacap cluster {}.", megacap.breakdown_display),
                body: format!(
                    "{cap_status_detail}. Megacap concentration stands at {}. A mandate cap shift changes the arithmetic, not the single-issuer drawdown risk.",
                    megacap.breakdown_display
                ),
                status: "filed".to_string(),
                stance: Some("challenges".to_string()),
                revision: 1,
                created_at: ctx.occurred_at.clone(),
                evidence_ids: vec![evd_positions_id.clone()],
                linked_contribution_ids: Vec::new(),
                latency_ms: Some(11_000),
                latency_display: Some("11s".to_string()),
                dissent: Some(true),
                query: Some(format!(
                    "policy: single_name_cap({}) · eligible: [AAPL, MSFT, NVDA]",
                    ctx.mandate.risk_band.value()
                )),
                in_collapsed_thread: Some(true),
                linked_briefing_artifact_id: None,
            },
            RebriefContribution {
                contribution_id: format!("ctb_quill_{}", ctx.id_suffix),
                room_id: ctx.room_id.clone(),
                order: base_order + 2,
                author: bot_author("prn_quill_bot", "Quill", "@quill"),
                kind: "dispatch".to_string(),
                title: "Services mix and FY2025 10-K page 14 still anchor the print.".to_string(),
                summary: "Services 24.1% of FY2025 revenue (+12.4% YoY); supply-chain note unchanged.".to_string(),
                body: "Fundamental evidence from the FY2025 10-K does not change when the room mandate shifts; only the sizing envelope changes.".to_string(),
                status: "filed".to_string(),
                stance: Some("supports".to_string()),
                revision: 1,
                created_at: ctx.occurred_at.clone(),
                evidence_ids: vec![evd_sec_id.clone(), evd_consensus_id.clone()],
                linked_contribution_ids: Vec::new(),
                latency_ms: Some(18_000),
                latency_display: Some("18s".to_string()),
                dissent: Some(false),
                query: Some(
                    "provider: edgar · form: 10-K · accession: 0000320193-25-000121".to_string(),
                ),
                in_collapsed_thread: Some(true),
                linked_briefing_artifact_id: None,
            },
            RebriefContribution {
                contribution_id: format!("ctb_ledger_{}", ctx.id_suffix),
                room_id: ctx.room_id.clone(),
                order: base_order + 3,
                author: bot_author("prn_ledger_bot", "Ledger", "@ledger"),
                kind: "dispatch".to_string(),
                title: "Provenance and conflict count updated for the active mandate.".to_string(),
                summary: format!(
                    "12 sources verified; {conflict_count} conflict flag(s) placed at top of ledger."
                ),
                body: format!(
                    "All 12 synthetic sources remain stamped and verified. Active conflict flags: {conflict_count}."
                ),
                status: "filed".to_string(),
                stance: Some("neutral".to_string()),
                revision: 1,
                created_at: ctx.occurred_at.clone(),
                evidence_ids: vec![evd_quote_id.clone(), evd_consensus_id.clone()],
                linked_contribution_ids: Vec::new(),
                latency_ms: Some(9_000),
                latency_display: Some("9s".to_string()),
                dissent: Some(false),
                query: Some(format!("provider: ledger · conflicts: {conflict_count}")),
                in_collapsed_thread: Some(true),
                linked_briefing_artifact_id: None,
            },
            RebriefContribution {
                contribution_id: format!("ctb_atlas_{}", ctx.id_suffix),
                room_id: ctx.room_id.clone(),
                order: base_order + 4,
                author: bot_author("prn_atlas_bot", "Atlas", "@atlas"),
                kind: "dispatch".to_string(),
                title: format!("Desk re-brief v{}: {stance_label}.", ctx.briefing_version),
                summary: format!("{stance_label} · {move_summary} · {window_label}."),
                body: lede.clone(),
                status: "filed".to_string(),
                stance: Some("supports".to_string()),
                revision: 1,
                created_at: ctx.occurred_at.clone(),
                evidence_ids: vec![
                    evd_positions_id.clone(),
                    evd_quote_id.clone(),
                    evd_sec_id.clone(),
                ],
                linked_contribution_ids: Vec::new(),
                latency_ms: Some(8_000),
                latency_display: Some("8s".to_string()),
                dissent: Some(false),
                query: Some(format!(
                    "derived: rebrief(v{}) · mandate({})",
                    ctx.briefing_version,
                    ctx.mandate.risk_band.value()
                )),
                in_collapsed_thread: Some(true),
                linked_briefing_artifact_id: None,
            },
        ];

        let contribution_ids: Vec<String> = contributions
            .iter()
            .map(|item| item.contribution_id.clone())
            .collect();
        let evidence_ids: Vec<String> = evidence
            .iter()
            .map(|item| item.evidence_id.clone())
            .collect();

        let briefing = BriefingArtifact {
            artifact_id: brief_id,
            room_id: ctx.room_id.clone(),
            kind: "briefing".to_string(),
            revision: 1,
            created_at: ctx.occurred_at.clone(),
            title: title.to_string(),
            lede,
            version: ctx.briefing_version,
            status: "current".to_string(),
            supersedes: ctx.prior_briefing_id.clone(),
            contribution_ids,
            evidence_ids: evidence_ids.clone(),
        };

        let verdict = RebriefVerdictArtifact {
            artifact_id: verdict_id,
            room_id: ctx.room_id.clone(),
            kind: "verdict".to_string(),
            revision: 1,
            created_at: ctx.occurred_at.clone(),
            verdict: format!("{stance_label} — {move_summary} {window_label}."),
            verdict_code: verdict_code.to_string(),
            confidence_label: "High confidence".to_string(),
            dissent: vec![DurableDissentItem {
                dissent_id: format!("dissent_nw_{}", ctx.id_suffix),
                contributor: bot_author("prn_vigil_bot", "Vigil", "@risk"),
                label: "objection".to_string(),
                position: format!(
                    "{cap_status_detail}; megacap cluster {}.",
                    megacap.breakdown_display
                ),
                rationale:
                    "A cap shift changes the arithmetic, not the single-thesis concentration risk."
                        .to_string(),
                evidence_ids: vec![evd_positions_id],
            }],
            status: "current".to_string(),
            stance_label: Some(stance_label.to_string()),
            move_summary: Some(move_summary),
            window_label: Some(window_label.to_string()),
            foot_note: Some(format!(
                "12 sources · {} · quotes 21:59 UTC · filings FY2025 · high confidence",
                ctx.mandate.summary()
            )),
        };

        Ok(GeneratedRebriefBundle {
            mandate,
            book,
            briefing,
            verdict,
            ledger,
            contributions,
            evidence,
        })
    }
}

/// Coordinates atomic versioned Night Wire mandate updates and non-destructive
/// re-briefings on top of [`AtomicMutationStore`].
#[derive(Debug, Clone)]
pub struct NightWireMandateCoordinator {
    store: AtomicMutationStore,
    generator: Arc<dyn RebriefGenerator>,
    clock: Arc<dyn MandateClock>,
}

impl NightWireMandateCoordinator {
    /// Creates a coordinator using [`FinanceRebriefGenerator`] and [`FixedMandateClock::default`].
    pub fn new(store: AtomicMutationStore) -> Self {
        Self {
            store,
            generator: Arc::new(FinanceRebriefGenerator),
            clock: Arc::new(FixedMandateClock::default()),
        }
    }

    /// Overrides the deterministic re-briefing generator (for example with a 3×3 scenario matrix).
    pub fn with_generator(mut self, generator: Arc<dyn RebriefGenerator>) -> Self {
        self.generator = generator;
        self
    }

    /// Overrides the UTC timestamp clock used for persisted mandate revisions and events.
    pub fn with_clock(mut self, clock: Arc<dyn MandateClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Atomically seeds an initial v1 Night Wire mandate and linked briefing bundle
    /// in a room that has no persisted Night Wire mandate yet.
    ///
    /// Replaying with the same `(actor_principal_id, room_id, idempotency_key, mandate)`
    /// returns the original committed result without creating duplicates.
    pub async fn seed_initial_mandate(
        &self,
        room_id: &str,
        actor_principal_id: &str,
        mandate: MandateConfig,
        idempotency_key: &str,
    ) -> Result<MandateUpdateResult, MandateError> {
        let parsed_room = parse_room_id(room_id)?;
        let parsed_actor = parse_principal_id(actor_principal_id)?;
        let parsed_key = parse_idempotency_key(idempotency_key)?;
        let fingerprint = seed_request_fingerprint(room_id, mandate)?;
        let occurred_at = self.validated_now()?;

        if let Some(replayed) = self
            .preflight_replay(
                &parsed_room,
                &parsed_actor,
                MANDATE_SEED_OPERATION,
                &parsed_key,
                &fingerprint,
                &occurred_at,
            )
            .await?
        {
            return Ok(replayed);
        }

        let snapshot = self
            .store
            .authorized_room_snapshot(&parsed_room, &parsed_actor)
            .await
            .map_err(map_mutation_error)?;
        let parsed_resources = parse_resources(snapshot.resources())?;
        let room_state = build_room_state(snapshot.metadata(), &parsed_resources);
        if room_state.current_mandate().is_some() {
            return Err(MandateError::Conflict {
                code: MandateConflictCode::StaleRevision,
                detail: "room already has a committed Night Wire mandate".to_string(),
            });
        }

        let current_rev = Revision::new(room_state.room_revision).map_err(|_| {
            MandateError::CorruptState("room revision exceeds SQLite range".to_string())
        })?;
        let id_suffix = deterministic_suffix(
            &parsed_room,
            &parsed_actor,
            MANDATE_SEED_OPERATION,
            parsed_key.as_str(),
        );
        let ctx = RebriefContext {
            room_id: room_id.to_string(),
            mandate,
            mandate_version: 1,
            briefing_version: room_state.next_briefing_version()?,
            prior_mandate_id: None,
            prior_briefing_id: room_state
                .current_briefing()
                .map(|brief| brief.artifact_id.clone()),
            next_contribution_order: room_state.next_contribution_order()?,
            occurred_at: occurred_at.clone(),
            id_suffix,
        };
        let bundle = self.generator.generate(&ctx)?;
        validate_generated_bundle(&bundle, &ctx)?;

        let comparison = None;
        let (lead_create, updates, trailing_creates) = build_atomic_batch(
            &parsed_room,
            &parsed_actor,
            MANDATE_SEED_OPERATION,
            &parsed_key,
            &fingerprint,
            current_rev,
            &ctx,
            &bundle,
            &parsed_resources,
            comparison.clone(),
        )?;
        let (final_revision, replayed) = self
            .store
            .commit_creates_and_updates_atomically(lead_create, updates, trailing_creates)
            .await
            .map_err(map_mutation_error)?;

        if replayed {
            return self
                .load_replayed_result_by_key(
                    &parsed_room,
                    &parsed_actor,
                    MANDATE_SEED_OPERATION,
                    &parsed_key,
                    &fingerprint,
                    &occurred_at,
                )
                .await;
        }
        Ok(MandateUpdateResult {
            mandate: bundle.mandate,
            room_revision: final_revision.get(),
            changed: true,
            rebrief_status: RebriefStatus::Completed,
            superseded_artifact_id: ctx.prior_mandate_id,
            briefing_artifact_id: Some(bundle.briefing.artifact_id),
        })
    }

    /// Processes a versioned Night Wire mandate update with strict validation,
    /// idempotency replay/conflict checks, optimistic concurrency, no-op
    /// short-circuiting, and atomic non-destructive re-briefing.
    pub async fn update_mandate(
        &self,
        command: MandateUpdateCommand,
    ) -> Result<MandateUpdateResult, MandateError> {
        let validated = validate_update_command(&command)?;
        let fingerprint = update_request_fingerprint(&validated)?;
        let occurred_at = self.validated_now()?;

        // Precedence 1: principal-scoped idempotency replay or conflict check.
        if let Some(ref key) = validated.idempotency_key {
            if let Some(replayed) = self
                .preflight_replay(
                    &validated.room_id,
                    &validated.actor_principal_id,
                    MANDATE_UPDATE_OPERATION,
                    key,
                    &fingerprint,
                    &occurred_at,
                )
                .await?
            {
                return Ok(replayed);
            }
        }

        let max_attempts = if validated.expected_revision.is_some() {
            1
        } else {
            MAX_UNGUARDED_CAS_RETRIES
        };

        for attempt in 0..max_attempts {
            let snapshot = self
                .store
                .authorized_room_snapshot(&validated.room_id, &validated.actor_principal_id)
                .await
                .map_err(map_mutation_error)?;
            let parsed_resources = parse_resources(snapshot.resources())?;
            let room_state = build_room_state(snapshot.metadata(), &parsed_resources);
            let current_room_revision = room_state.room_revision;

            // Precedence 2: optimistic concurrency guard (`expected_revision`) checked
            // even before no-op short-circuiting so stale callers always get 409.
            if let Some(expected) = validated.expected_revision {
                if expected != current_room_revision {
                    if let Some(ref key) = validated.idempotency_key {
                        if let Some(replayed) = self
                            .preflight_replay(
                                &validated.room_id,
                                &validated.actor_principal_id,
                                MANDATE_UPDATE_OPERATION,
                                key,
                                &fingerprint,
                                &occurred_at,
                            )
                            .await?
                        {
                            return Ok(replayed);
                        }
                    }
                    return Err(MandateError::Conflict {
                        code: MandateConflictCode::StaleRevision,
                        detail: format!(
                            "stale room revision: expected {expected}, actual {current_room_revision}"
                        ),
                    });
                }
            }

            let active_mandate_record = room_state.current_mandate();
            let active_config = match active_mandate_record {
                Some(record) => parse_persisted_mandate_config(&record.mandate)?,
                None => MandateConfig::default(),
            };

            let target_config = MandateConfig {
                risk_band: validated.risk_band.unwrap_or(active_config.risk_band),
                horizon: validated.horizon.unwrap_or(active_config.horizon),
                coverage: validated.coverage.unwrap_or(active_config.coverage),
            };

            // Precedence 3: no-op short-circuit (zero new versions, zero writes, zero events).
            if target_config == active_config {
                let mandate = match active_mandate_record {
                    Some(record) => record.mandate.clone(),
                    None => synthesize_default_mandate(
                        validated.room_id.as_str(),
                        active_config,
                        &occurred_at,
                    )?,
                };
                return Ok(MandateUpdateResult {
                    mandate,
                    room_revision: current_room_revision,
                    changed: false,
                    rebrief_status: RebriefStatus::Unchanged,
                    superseded_artifact_id: None,
                    briefing_artifact_id: None,
                });
            }

            let next_mandate_version = room_state.next_mandate_version()?;
            let next_briefing_version = room_state.next_briefing_version()?;
            let next_contribution_order = room_state.next_contribution_order()?;
            let (effective_key, id_suffix) = match validated.idempotency_key.clone() {
                Some(key) => {
                    let suffix = deterministic_suffix(
                        &validated.room_id,
                        &validated.actor_principal_id,
                        MANDATE_UPDATE_OPERATION,
                        key.as_str(),
                    );
                    (key, suffix)
                }
                None => {
                    let key = synthesize_auto_idempotency_key(
                        &validated.room_id,
                        &validated.actor_principal_id,
                        current_room_revision,
                        next_mandate_version,
                        &fingerprint,
                        &occurred_at,
                    )?;
                    let suffix = deterministic_unkeyed_suffix(
                        &validated.room_id,
                        &validated.actor_principal_id,
                        current_room_revision,
                        next_mandate_version,
                        &fingerprint,
                        &occurred_at,
                    );
                    (key, suffix)
                }
            };
            let ctx = RebriefContext {
                room_id: validated.room_id.as_str().to_string(),
                mandate: target_config,
                mandate_version: next_mandate_version,
                briefing_version: next_briefing_version,
                prior_mandate_id: active_mandate_record
                    .map(|record| record.mandate.artifact_id.clone()),
                prior_briefing_id: room_state
                    .current_briefing()
                    .map(|brief| brief.artifact_id.clone()),
                next_contribution_order,
                occurred_at: occurred_at.clone(),
                id_suffix,
            };

            let bundle = self.generator.generate(&ctx)?;
            validate_generated_bundle(&bundle, &ctx)?;

            let comparison =
                compute_mandate_room_rebrief_comparison(&room_state, active_config, &bundle, &ctx)?;

            let cas_revision = Revision::new(current_room_revision).map_err(|_| {
                MandateError::CorruptState("room revision exceeds SQLite range".to_string())
            })?;
            let (lead_create, updates, trailing_creates) = build_atomic_batch(
                &validated.room_id,
                &validated.actor_principal_id,
                MANDATE_UPDATE_OPERATION,
                &effective_key,
                &fingerprint,
                cas_revision,
                &ctx,
                &bundle,
                &parsed_resources,
                comparison.clone(),
            )?;

            match self
                .store
                .commit_creates_and_updates_atomically(lead_create, updates, trailing_creates)
                .await
            {
                Ok((final_revision, replayed)) => {
                    if replayed {
                        return self
                            .load_replayed_result_by_key(
                                &validated.room_id,
                                &validated.actor_principal_id,
                                MANDATE_UPDATE_OPERATION,
                                &effective_key,
                                &fingerprint,
                                &occurred_at,
                            )
                            .await;
                    }
                    return Ok(MandateUpdateResult {
                        mandate: bundle.mandate,
                        room_revision: final_revision.get(),
                        changed: true,
                        rebrief_status: RebriefStatus::Completed,
                        superseded_artifact_id: ctx.prior_mandate_id,
                        briefing_artifact_id: Some(bundle.briefing.artifact_id),
                    });
                }
                Err(MutationError::StaleRevision { .. })
                    if validated.expected_revision.is_none() && attempt + 1 < max_attempts =>
                {
                    // Another concurrent writer committed between our snapshot read and
                    // `BEGIN IMMEDIATE`. Re-read and re-evaluate against the latest state.
                    continue;
                }
                Err(error @ MutationError::StaleRevision { .. }) => {
                    if let Some(replayed) = self
                        .preflight_replay(
                            &validated.room_id,
                            &validated.actor_principal_id,
                            MANDATE_UPDATE_OPERATION,
                            &effective_key,
                            &fingerprint,
                            &occurred_at,
                        )
                        .await?
                    {
                        return Ok(replayed);
                    }
                    return Err(map_mutation_error(error));
                }
                Err(error) => return Err(map_mutation_error(error)),
            }
        }

        Err(MandateError::Conflict {
            code: MandateConflictCode::StaleRevision,
            detail: "concurrent mandate updates exceeded retry budget".to_string(),
        })
    }

    /// Reads the complete authorized Night Wire mandate and briefing history for a room.
    pub async fn room_state(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<NightWireMandateRoomState, MandateError> {
        let parsed_room = parse_room_id(room_id)?;
        let parsed_actor = parse_principal_id(actor_principal_id)?;
        let snapshot = self
            .store
            .authorized_room_snapshot(&parsed_room, &parsed_actor)
            .await
            .map_err(map_mutation_error)?;
        parse_room_state(snapshot.metadata(), snapshot.resources())
    }

    /// Returns all persisted mandate versions for a room in ascending version order.
    pub async fn mandate_history(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<Vec<MandateVersionRecord>, MandateError> {
        Ok(self.room_state(room_id, actor_principal_id).await?.mandates)
    }

    /// Returns all persisted briefing versions for a room in ascending version order.
    pub async fn briefing_history(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<Vec<BriefingArtifact>, MandateError> {
        Ok(self
            .room_state(room_id, actor_principal_id)
            .await?
            .briefings)
    }

    fn validated_now(&self) -> Result<String, MandateError> {
        let timestamp = self.clock.now_utc();
        validate_utc_timestamp(&timestamp)?;
        Ok(timestamp)
    }

    async fn preflight_replay(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        operation: &str,
        idempotency_key: &IdempotencyKey,
        fingerprint: &RequestFingerprint,
        occurred_at: &str,
    ) -> Result<Option<MandateUpdateResult>, MandateError> {
        let probe = build_preflight_probe(
            room_id,
            actor_principal_id,
            operation,
            idempotency_key,
            fingerprint,
            occurred_at,
        )?;
        let Some(outcome) = self
            .store
            .preflight_create_resource(&probe)
            .await
            .map_err(map_mutation_error)?
        else {
            return Ok(None);
        };
        let result = self
            .load_committed_result_any_revision(outcome.receipt().resource_id())
            .await?;
        Ok(Some(result))
    }

    async fn load_replayed_result_by_key(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        operation: &str,
        idempotency_key: &IdempotencyKey,
        fingerprint: &RequestFingerprint,
        occurred_at: &str,
    ) -> Result<MandateUpdateResult, MandateError> {
        self.preflight_replay(
            room_id,
            actor_principal_id,
            operation,
            idempotency_key,
            fingerprint,
            occurred_at,
        )
        .await?
        .ok_or_else(|| {
            MandateError::CorruptState(
                "replayed mandate idempotency record disappeared".to_string(),
            )
        })
    }

    async fn load_committed_result_any_revision(
        &self,
        resource_id: &ResourceId,
    ) -> Result<MandateUpdateResult, MandateError> {
        let state = self
            .store
            .resource_state(resource_id)
            .await
            .map_err(map_mutation_error)?
            .ok_or_else(|| {
                MandateError::CorruptState(format!(
                    "committed mandate resource {} not found",
                    resource_id.as_str()
                ))
            })?;
        let durable: DurableMandateResource =
            serde_json::from_str(state.state_json()).map_err(|error| {
                MandateError::CorruptState(format!(
                    "invalid durable mandate resource {}: {error}",
                    resource_id.as_str()
                ))
            })?;
        match durable {
            DurableMandateResource::Mandate {
                committed_result, ..
            } => Ok(*committed_result),
            _ => Err(MandateError::CorruptState(format!(
                "resource {} is not a Night Wire mandate record",
                resource_id.as_str()
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum DurableMandateResource {
    #[serde(rename = "night_wire_mandate")]
    Mandate {
        version: u64,
        supersedes: Option<String>,
        mandate: Box<MandateArtifact>,
        committed_result: Box<MandateUpdateResult>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comparison: Option<Box<RebriefComparisonSummary>>,
    },
    #[serde(rename = "night_wire_book")]
    Book {
        version: u64,
        supersedes: Option<String>,
        book: Box<BookArtifact>,
    },
    #[serde(rename = "night_wire_briefing")]
    Briefing {
        briefing: Box<BriefingArtifact>,
        evidence: Vec<EvidenceArtifact>,
    },
    #[serde(rename = "night_wire_verdict")]
    Verdict {
        version: u64,
        supersedes: Option<String>,
        verdict: Box<RebriefVerdictArtifact>,
    },
    #[serde(rename = "night_wire_ledger")]
    Ledger {
        version: u64,
        supersedes: Option<String>,
        ledger: Box<LedgerArtifact>,
    },
    #[serde(rename = "night_wire_dispatch")]
    Dispatch {
        briefing_version: u64,
        contribution: Box<RebriefContribution>,
    },
}

struct ParsedMandateResources {
    mandates: Vec<(
        MandateVersionRecord,
        Revision,
        Box<MandateUpdateResult>,
        Option<RebriefComparisonSummary>,
    )>,
    briefings: Vec<(BriefingArtifact, Revision, Vec<EvidenceArtifact>)>,
    books: Vec<(BookArtifact, u64, Option<String>, Revision)>,
    verdicts: Vec<(RebriefVerdictArtifact, u64, Option<String>, Revision)>,
    ledgers: Vec<(LedgerArtifact, u64, Option<String>, Revision)>,
    contributions: Vec<RebriefContribution>,
}

impl NightWireMandateRoomState {
    fn next_mandate_version(&self) -> Result<u64, MandateError> {
        self.mandates
            .iter()
            .map(|record| record.version)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| {
                MandateError::CorruptState("mandate version counter overflow".to_string())
            })
    }

    fn next_briefing_version(&self) -> Result<u64, MandateError> {
        self.briefings
            .iter()
            .map(|briefing| briefing.version)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| {
                MandateError::CorruptState("briefing version counter overflow".to_string())
            })
    }

    fn next_contribution_order(&self) -> Result<u64, MandateError> {
        self.contributions
            .iter()
            .map(|contribution| contribution.order)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| {
                MandateError::CorruptState("contribution order counter overflow".to_string())
            })
    }
}

struct ValidatedUpdateCommand {
    room_id: RoomId,
    actor_principal_id: PrincipalId,
    risk_band: Option<RiskBand>,
    horizon: Option<Horizon>,
    coverage: Option<Coverage>,
    expected_revision: Option<u64>,
    idempotency_key: Option<IdempotencyKey>,
}

fn validate_update_command(
    command: &MandateUpdateCommand,
) -> Result<ValidatedUpdateCommand, MandateError> {
    let mut errors = Vec::new();

    let room_id = match RoomId::parse(&command.room_id) {
        Ok(id) if is_contract_identifier(id.as_str()) && id.as_str().len() <= MAX_ROOM_ID_LEN => {
            Some(id)
        }
        _ => {
            errors.push(MandateValidationFieldError {
                field: "room_id".to_string(),
                code: "invalid_identifier".to_string(),
                message: "room_id must match the contract identifier pattern within length bounds"
                    .to_string(),
            });
            None
        }
    };

    let actor_principal_id = match PrincipalId::parse(&command.actor_principal_id) {
        Ok(id) if is_contract_identifier(id.as_str()) => Some(id),
        _ => {
            errors.push(MandateValidationFieldError {
                field: "actor_principal_id".to_string(),
                code: "invalid_identifier".to_string(),
                message: "actor_principal_id must match the contract identifier pattern"
                    .to_string(),
            });
            None
        }
    };

    if command.risk_band.is_none() && command.horizon.is_none() && command.coverage.is_none() {
        errors.push(MandateValidationFieldError {
            field: "mandate".to_string(),
            code: "at_least_one_field_required".to_string(),
            message: "at least one of risk_band, horizon, or coverage must be provided".to_string(),
        });
    }

    let risk_band = match command.risk_band.as_deref() {
        None => None,
        Some(raw) => match RiskBand::from_str(raw) {
            Ok(parsed) if parsed.value() == raw => Some(parsed),
            _ => {
                errors.push(MandateValidationFieldError {
                    field: "risk_band".to_string(),
                    code: "invalid_enum".to_string(),
                    message: "risk_band must be one of conservative, balanced, active".to_string(),
                });
                None
            }
        },
    };

    let horizon = match command.horizon.as_deref() {
        None => None,
        Some(raw) => match Horizon::from_str(raw) {
            Ok(parsed) if parsed.value() == raw => Some(parsed),
            _ => {
                errors.push(MandateValidationFieldError {
                    field: "horizon".to_string(),
                    code: "invalid_enum".to_string(),
                    message: "horizon must be one of 5y, 10y, 20y".to_string(),
                });
                None
            }
        },
    };

    let coverage = match command.coverage.as_deref() {
        None => None,
        Some(raw) => match Coverage::from_str(raw) {
            Ok(parsed) if parsed.value() == raw => Some(parsed),
            _ => {
                errors.push(MandateValidationFieldError {
                    field: "coverage".to_string(),
                    code: "invalid_enum".to_string(),
                    message: "coverage must be one of us, usdm, global".to_string(),
                });
                None
            }
        },
    };

    let idempotency_key = match command.idempotency_key.as_deref() {
        None => None,
        Some(raw) => match IdempotencyKey::parse(raw) {
            Ok(parsed) => Some(parsed),
            Err(_) => {
                errors.push(MandateValidationFieldError {
                    field: "idempotency_key".to_string(),
                    code: "invalid_format".to_string(),
                    message:
                        "idempotency_key must be 8-128 characters matching ^[A-Za-z0-9][A-Za-z0-9_.:-]{7,127}$"
                            .to_string(),
                });
                None
            }
        },
    };

    if !errors.is_empty() {
        return Err(MandateError::Validation(errors));
    }

    Ok(ValidatedUpdateCommand {
        room_id: room_id
            .ok_or_else(|| MandateError::CorruptState("validated room_id missing".to_string()))?,
        actor_principal_id: actor_principal_id.ok_or_else(|| {
            MandateError::CorruptState("validated actor_principal_id missing".to_string())
        })?,
        risk_band,
        horizon,
        coverage,
        expected_revision: command.expected_revision,
        idempotency_key,
    })
}

fn parse_room_id(value: &str) -> Result<RoomId, MandateError> {
    RoomId::parse(value)
        .ok()
        .filter(|id| is_contract_identifier(id.as_str()) && id.as_str().len() <= MAX_ROOM_ID_LEN)
        .ok_or_else(|| {
            MandateError::Validation(vec![MandateValidationFieldError {
                field: "room_id".to_string(),
                code: "invalid_identifier".to_string(),
                message: "room_id must match the contract identifier pattern within length bounds"
                    .to_string(),
            }])
        })
}

fn parse_principal_id(value: &str) -> Result<PrincipalId, MandateError> {
    PrincipalId::parse(value)
        .ok()
        .filter(|id| is_contract_identifier(id.as_str()))
        .ok_or_else(|| {
            MandateError::Validation(vec![MandateValidationFieldError {
                field: "actor_principal_id".to_string(),
                code: "invalid_identifier".to_string(),
                message: "actor_principal_id must match the contract identifier pattern"
                    .to_string(),
            }])
        })
}

fn parse_idempotency_key(value: &str) -> Result<IdempotencyKey, MandateError> {
    IdempotencyKey::parse(value).map_err(|_| {
        MandateError::Validation(vec![MandateValidationFieldError {
            field: "idempotency_key".to_string(),
            code: "invalid_format".to_string(),
            message:
                "idempotency_key must be 8-128 characters matching ^[A-Za-z0-9][A-Za-z0-9_.:-]{7,127}$"
                    .to_string(),
        }])
    })
}

fn parse_persisted_mandate_config(
    mandate: &MandateArtifact,
) -> Result<MandateConfig, MandateError> {
    let risk_band = RiskBand::from_str(&mandate.risk_band).map_err(|error| {
        MandateError::CorruptState(format!("persisted mandate risk_band invalid: {error}"))
    })?;
    let horizon = match mandate.horizon.as_deref() {
        Some(raw) => Horizon::from_str(raw).map_err(|error| {
            MandateError::CorruptState(format!("persisted mandate horizon invalid: {error}"))
        })?,
        None => MandateConfig::default().horizon,
    };
    let coverage = match mandate.coverage.as_deref() {
        Some(raw) => Coverage::from_str(raw).map_err(|error| {
            MandateError::CorruptState(format!("persisted mandate coverage invalid: {error}"))
        })?,
        None => MandateConfig::default().coverage,
    };
    Ok(MandateConfig::new(risk_band, horizon, coverage))
}

fn parse_resources(
    resources: &[RoomResourceState],
) -> Result<ParsedMandateResources, MandateError> {
    let mut parsed = ParsedMandateResources {
        mandates: Vec::new(),
        briefings: Vec::new(),
        books: Vec::new(),
        verdicts: Vec::new(),
        ledgers: Vec::new(),
        contributions: Vec::new(),
    };
    for resource in resources {
        let value: Value = serde_json::from_str(resource.state_json()).map_err(|error| {
            MandateError::CorruptState(format!(
                "resource {} is not valid JSON: {error}",
                resource.resource_id().as_str()
            ))
        })?;
        let Some(kind) = value.get("kind").and_then(Value::as_str) else {
            continue;
        };
        if !matches!(
            kind,
            "night_wire_mandate"
                | "night_wire_book"
                | "night_wire_briefing"
                | "night_wire_verdict"
                | "night_wire_ledger"
                | "night_wire_dispatch"
        ) {
            continue;
        }
        let item: DurableMandateResource = serde_json::from_value(value).map_err(|error| {
            MandateError::CorruptState(format!(
                "resource {} failed Night Wire mandate schema decode: {error}",
                resource.resource_id().as_str()
            ))
        })?;
        match item {
            DurableMandateResource::Mandate {
                version,
                supersedes,
                mandate,
                committed_result,
                comparison,
            } => {
                parsed.mandates.push((
                    MandateVersionRecord {
                        version,
                        supersedes,
                        mandate: *mandate,
                    },
                    resource.revision(),
                    committed_result,
                    comparison.map(|c| *c),
                ));
            }
            DurableMandateResource::Book {
                version,
                supersedes,
                book,
            } => {
                parsed
                    .books
                    .push((*book, version, supersedes, resource.revision()));
            }
            DurableMandateResource::Briefing { briefing, evidence } => {
                parsed
                    .briefings
                    .push((*briefing, resource.revision(), evidence));
            }
            DurableMandateResource::Verdict {
                version,
                supersedes,
                verdict,
            } => {
                parsed
                    .verdicts
                    .push((*verdict, version, supersedes, resource.revision()));
            }
            DurableMandateResource::Ledger {
                version,
                supersedes,
                ledger,
            } => {
                parsed
                    .ledgers
                    .push((*ledger, version, supersedes, resource.revision()));
            }
            DurableMandateResource::Dispatch { contribution, .. } => {
                parsed.contributions.push(*contribution);
            }
        }
    }

    parsed.mandates.sort_by(|a, b| {
        a.0.version
            .cmp(&b.0.version)
            .then_with(|| a.0.mandate.artifact_id.cmp(&b.0.mandate.artifact_id))
    });
    parsed.briefings.sort_by(|a, b| {
        a.0.version
            .cmp(&b.0.version)
            .then_with(|| a.0.artifact_id.cmp(&b.0.artifact_id))
    });
    parsed.books.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.0.artifact_id.cmp(&b.0.artifact_id))
    });
    parsed.verdicts.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.0.artifact_id.cmp(&b.0.artifact_id))
    });
    parsed.ledgers.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.0.artifact_id.cmp(&b.0.artifact_id))
    });
    parsed.contributions.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.contribution_id.cmp(&b.contribution_id))
    });

    Ok(parsed)
}

fn build_room_state(
    metadata: &terminalq_store::tx::AuthorizedRoomMetadata,
    parsed: &ParsedMandateResources,
) -> NightWireMandateRoomState {
    let mut evidence = Vec::new();
    let mut briefings = Vec::with_capacity(parsed.briefings.len());
    for (briefing, _, items) in &parsed.briefings {
        briefings.push(briefing.clone());
        evidence.extend(items.iter().cloned());
    }

    NightWireMandateRoomState {
        room_id: metadata.room_id().as_str().to_string(),
        room_revision: metadata.revision().get(),
        last_event_sequence: metadata.last_event_sequence(),
        mandates: parsed
            .mandates
            .iter()
            .map(|(r, _, _, _)| r.clone())
            .collect(),
        briefings,
        books: parsed.books.iter().map(|(b, _, _, _)| b.clone()).collect(),
        verdicts: parsed
            .verdicts
            .iter()
            .map(|(v, _, _, _)| v.clone())
            .collect(),
        ledgers: parsed
            .ledgers
            .iter()
            .map(|(l, _, _, _)| l.clone())
            .collect(),
        contributions: parsed.contributions.clone(),
        evidence,
    }
}

fn parse_room_state(
    metadata: &terminalq_store::tx::AuthorizedRoomMetadata,
    resources: &[RoomResourceState],
) -> Result<NightWireMandateRoomState, MandateError> {
    let parsed = parse_resources(resources)?;
    Ok(build_room_state(metadata, &parsed))
}

fn build_preflight_probe(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    operation: &str,
    idempotency_key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    occurred_at: &str,
) -> Result<CreateResourceMutation, MandateError> {
    let resource_id = ResourceId::parse(PROBE_RESOURCE_ID).map_err(|_| {
        MandateError::CorruptState("invalid preflight probe resource id".to_string())
    })?;
    let event_id = EventId::parse(PROBE_EVENT_ID)
        .map_err(|_| MandateError::CorruptState("invalid preflight probe event id".to_string()))?;
    let event = NewEvent::new(
        event_id,
        "artifact.published",
        json!({
            "artifact_id": PROBE_RESOURCE_ID,
            "artifact_kind": "mandate",
            "revision": 1,
            "version": 1,
            "status": "current",
        })
        .to_string(),
        occurred_at,
    )
    .map_err(map_mutation_error)?;
    Ok(CreateResourceMutation {
        actor_principal_id: actor_principal_id.clone(),
        operation: operation.to_string(),
        idempotency_key: idempotency_key.clone(),
        request_fingerprint: fingerprint.clone(),
        room_id: room_id.clone(),
        resource_id,
        expected_room_revision: None,
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json: "{}".to_string(),
        occurred_at: occurred_at.to_string(),
        events: vec![event],
    })
}

#[allow(clippy::too_many_arguments)]
fn build_superseded_update(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    artifact_id: &str,
    artifact_kind: &str,
    next_entity_revision: u64,
    version: u64,
    state: &DurableMandateResource,
    occurred_at: &str,
    event_id: EventId,
) -> Result<UpdateResourceMutation, MandateError> {
    let event = NewEvent::new(
        event_id,
        "artifact.published",
        json!({
            "artifact_id": artifact_id,
            "artifact_kind": artifact_kind,
            "revision": next_entity_revision,
            "version": version,
            "status": "superseded",
        })
        .to_string(),
        occurred_at,
    )
    .map_err(map_mutation_error)?;
    Ok(UpdateResourceMutation {
        actor_principal_id: actor_principal_id.clone(),
        room_id: room_id.clone(),
        resource_id: parse_resource_id(artifact_id)?,
        expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json: serde_json::to_string(state)
            .map_err(|error| MandateError::CorruptState(error.to_string()))?,
        occurred_at: occurred_at.to_string(),
        events: vec![event],
    })
}

#[allow(clippy::too_many_arguments)]
fn build_artifact_trailing_create(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    operation: String,
    idempotency_key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    artifact_id: &str,
    artifact_kind: &str,
    version: u64,
    state: &DurableMandateResource,
    occurred_at: &str,
    event_id: EventId,
) -> Result<CreateResourceMutation, MandateError> {
    let event = NewEvent::new(
        event_id,
        "artifact.published",
        json!({
            "artifact_id": artifact_id,
            "artifact_kind": artifact_kind,
            "revision": 1,
            "version": version,
            "status": "current",
        })
        .to_string(),
        occurred_at,
    )
    .map_err(map_mutation_error)?;
    Ok(CreateResourceMutation {
        actor_principal_id: actor_principal_id.clone(),
        operation,
        idempotency_key: idempotency_key.clone(),
        request_fingerprint: fingerprint.clone(),
        room_id: room_id.clone(),
        resource_id: parse_resource_id(artifact_id)?,
        expected_room_revision: None,
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json: serde_json::to_string(state)
            .map_err(|error| MandateError::CorruptState(error.to_string()))?,
        occurred_at: occurred_at.to_string(),
        events: vec![event],
    })
}

#[allow(clippy::too_many_arguments)]
fn build_atomic_batch(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    lead_operation: &str,
    idempotency_key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    expected_room_revision: Revision,
    ctx: &RebriefContext,
    bundle: &GeneratedRebriefBundle,
    parsed: &ParsedMandateResources,
    comparison: Option<RebriefComparisonSummary>,
) -> Result<
    (
        CreateResourceMutation,
        Vec<UpdateResourceMutation>,
        Vec<CreateResourceMutation>,
    ),
    MandateError,
> {
    let mut event_seq = 0_usize;
    let mut next_event_id = || -> Result<EventId, MandateError> {
        event_seq += 1;
        EventId::parse(format!("evt_nw_{}.{event_seq:04}", ctx.id_suffix)).map_err(|_| {
            MandateError::CorruptState("generated durable event id is invalid".to_string())
        })
    };

    let committed_result = MandateUpdateResult {
        mandate: bundle.mandate.clone(),
        room_revision: 0, // Materialized atomically inside SQLite transaction.
        changed: true,
        rebrief_status: RebriefStatus::Completed,
        superseded_artifact_id: ctx.prior_mandate_id.clone(),
        briefing_artifact_id: Some(bundle.briefing.artifact_id.clone()),
    };

    // 1. Lead create: new MandateArtifact with `mandate.updated` FIRST, then `artifact.published`.
    let mandate_resource_id = parse_resource_id(&bundle.mandate.artifact_id)?;
    let mandate_updated_event = NewEvent::new(
        next_event_id()?,
        "mandate.updated",
        json!({
            "artifact_id": bundle.mandate.artifact_id,
            "revision": 1,
            "risk_band": bundle.mandate.risk_band,
            "horizon": bundle.mandate.horizon.as_deref().unwrap_or(ctx.mandate.horizon.value()),
            "coverage": bundle.mandate.coverage.as_deref().unwrap_or(ctx.mandate.coverage.value()),
            "summary": bundle.mandate.summary.as_deref().unwrap_or(&ctx.mandate.summary()),
            "rebrief_status": "completed",
            "superseded_artifact_id": ctx.prior_mandate_id,
            "briefing_artifact_id": Some(&bundle.briefing.artifact_id),
        })
        .to_string(),
        &ctx.occurred_at,
    )
    .map_err(map_mutation_error)?;
    let mandate_published_event = NewEvent::new(
        next_event_id()?,
        "artifact.published",
        json!({
            "artifact_id": bundle.mandate.artifact_id,
            "artifact_kind": "mandate",
            "revision": 1,
            "version": ctx.mandate_version,
            "status": "current",
        })
        .to_string(),
        &ctx.occurred_at,
    )
    .map_err(map_mutation_error)?;

    let lead_state = DurableMandateResource::Mandate {
        version: ctx.mandate_version,
        supersedes: ctx.prior_mandate_id.clone(),
        mandate: Box::new(bundle.mandate.clone()),
        committed_result: Box::new(committed_result),
        comparison: comparison.map(Box::new),
    };
    let lead_create = CreateResourceMutation {
        actor_principal_id: actor_principal_id.clone(),
        operation: lead_operation.to_string(),
        idempotency_key: idempotency_key.clone(),
        request_fingerprint: fingerprint.clone(),
        room_id: room_id.clone(),
        resource_id: mandate_resource_id,
        expected_room_revision: Some(expected_room_revision),
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: Some("/committed_result/room_revision".to_string()),
        state_json: serde_json::to_string(&lead_state)
            .map_err(|error| MandateError::CorruptState(error.to_string()))?,
        occurred_at: ctx.occurred_at.clone(),
        events: vec![mandate_updated_event, mandate_published_event],
    };

    // 2. Updates: mark prior active mandate, briefing, book, verdict, and ledger `superseded`
    // while preserving all historical fields and prior `committed_result` verbatim.
    let mut updates = Vec::new();
    let current_mandate = parsed
        .mandates
        .iter()
        .rev()
        .find(|(record, _, _, _)| record.mandate.status == "current");
    if let Some((prior_mandate, prior_entity_rev, prior_committed_result, prior_comparison)) =
        current_mandate
    {
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| MandateError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_mandate.mandate.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableMandateResource::Mandate {
            version: prior_mandate.version,
            supersedes: prior_mandate.supersedes.clone(),
            mandate: Box::new(superseded),
            committed_result: prior_committed_result.clone(),
            comparison: prior_comparison.clone().map(Box::new),
        };
        updates.push(build_superseded_update(
            room_id,
            actor_principal_id,
            &prior_mandate.mandate.artifact_id,
            "mandate",
            next_rev,
            prior_mandate.version,
            &state,
            &ctx.occurred_at,
            next_event_id()?,
        )?);
    }

    let current_briefing = parsed
        .briefings
        .iter()
        .rev()
        .find(|(briefing, _, _)| briefing.status == "current");
    if let Some((prior_briefing, prior_entity_rev, prior_evidence)) = current_briefing {
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| MandateError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_briefing.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableMandateResource::Briefing {
            briefing: Box::new(superseded),
            evidence: prior_evidence.clone(),
        };
        updates.push(build_superseded_update(
            room_id,
            actor_principal_id,
            &prior_briefing.artifact_id,
            "briefing",
            next_rev,
            prior_briefing.version,
            &state,
            &ctx.occurred_at,
            next_event_id()?,
        )?);
    }

    let current_book = parsed
        .books
        .iter()
        .rev()
        .find(|(book, _, _, _)| book.status == "current");
    if let Some((prior_book, prior_version, prior_supersedes, prior_entity_rev)) = current_book {
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| MandateError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_book.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableMandateResource::Book {
            version: *prior_version,
            supersedes: prior_supersedes.clone(),
            book: Box::new(superseded),
        };
        updates.push(build_superseded_update(
            room_id,
            actor_principal_id,
            &prior_book.artifact_id,
            "book",
            next_rev,
            *prior_version,
            &state,
            &ctx.occurred_at,
            next_event_id()?,
        )?);
    }

    let current_verdict = parsed
        .verdicts
        .iter()
        .rev()
        .find(|(verdict, _, _, _)| verdict.status == "current");
    if let Some((prior_verdict, prior_version, prior_supersedes, prior_entity_rev)) =
        current_verdict
    {
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| MandateError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_verdict.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableMandateResource::Verdict {
            version: *prior_version,
            supersedes: prior_supersedes.clone(),
            verdict: Box::new(superseded),
        };
        updates.push(build_superseded_update(
            room_id,
            actor_principal_id,
            &prior_verdict.artifact_id,
            "verdict",
            next_rev,
            *prior_version,
            &state,
            &ctx.occurred_at,
            next_event_id()?,
        )?);
    }

    let current_ledger = parsed
        .ledgers
        .iter()
        .rev()
        .find(|(ledger, _, _, _)| ledger.status == "current");
    if let Some((prior_ledger, prior_version, prior_supersedes, prior_entity_rev)) = current_ledger
    {
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| MandateError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_ledger.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableMandateResource::Ledger {
            version: *prior_version,
            supersedes: prior_supersedes.clone(),
            ledger: Box::new(superseded),
        };
        updates.push(build_superseded_update(
            room_id,
            actor_principal_id,
            &prior_ledger.artifact_id,
            "ledger",
            next_rev,
            *prior_version,
            &state,
            &ctx.occurred_at,
            next_event_id()?,
        )?);
    }

    // 3. Trailing creates: recomputed Book, re-filed Dispatches, linked Briefing, Verdict, Ledger.
    let mut trailing_creates = Vec::with_capacity(4 + bundle.contributions.len());

    let book_state = DurableMandateResource::Book {
        version: ctx.mandate_version,
        supersedes: current_book.map(|(b, _, _, _)| b.artifact_id.clone()),
        book: Box::new(bundle.book.clone()),
    };
    trailing_creates.push(build_artifact_trailing_create(
        room_id,
        actor_principal_id,
        format!("{lead_operation}.book"),
        idempotency_key,
        fingerprint,
        &bundle.book.artifact_id,
        "book",
        ctx.mandate_version,
        &book_state,
        &ctx.occurred_at,
        next_event_id()?,
    )?);

    for (index, contribution) in bundle.contributions.iter().enumerate() {
        let dispatch_state = DurableMandateResource::Dispatch {
            briefing_version: ctx.briefing_version,
            contribution: Box::new(contribution.clone()),
        };
        let mut author_json = json!({
            "principal_id": contribution.author.principal_id,
            "kind": contribution.author.kind,
            "display_name": contribution.author.display_name,
        });
        if let Some(handle) = contribution.author.handle.as_deref() {
            if let Some(obj) = author_json.as_object_mut() {
                obj.insert("handle".to_string(), json!(handle));
            }
        }
        let contribution_event = NewEvent::new(
            next_event_id()?,
            "contribution.created",
            json!({
                "contribution_id": contribution.contribution_id,
                "order": contribution.order,
                "author": author_json,
                "contribution_kind": contribution.kind,
                "title": contribution.title,
                "summary": contribution.summary,
                "status": contribution.status,
                "stance": contribution.stance,
            })
            .to_string(),
            &ctx.occurred_at,
        )
        .map_err(map_mutation_error)?;
        trailing_creates.push(CreateResourceMutation {
            actor_principal_id: actor_principal_id.clone(),
            operation: format!("{lead_operation}.dispatch.{index}"),
            idempotency_key: idempotency_key.clone(),
            request_fingerprint: fingerprint.clone(),
            room_id: room_id.clone(),
            resource_id: parse_resource_id(&contribution.contribution_id)?,
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: serde_json::to_string(&dispatch_state)
                .map_err(|error| MandateError::CorruptState(error.to_string()))?,
            occurred_at: ctx.occurred_at.clone(),
            events: vec![contribution_event],
        });
    }

    let briefing_state = DurableMandateResource::Briefing {
        briefing: Box::new(bundle.briefing.clone()),
        evidence: bundle.evidence.clone(),
    };
    trailing_creates.push(build_artifact_trailing_create(
        room_id,
        actor_principal_id,
        format!("{lead_operation}.briefing"),
        idempotency_key,
        fingerprint,
        &bundle.briefing.artifact_id,
        "briefing",
        bundle.briefing.version,
        &briefing_state,
        &ctx.occurred_at,
        next_event_id()?,
    )?);

    let verdict_state = DurableMandateResource::Verdict {
        version: ctx.briefing_version,
        supersedes: current_verdict.map(|(v, _, _, _)| v.artifact_id.clone()),
        verdict: Box::new(bundle.verdict.clone()),
    };
    trailing_creates.push(build_artifact_trailing_create(
        room_id,
        actor_principal_id,
        format!("{lead_operation}.verdict"),
        idempotency_key,
        fingerprint,
        &bundle.verdict.artifact_id,
        "verdict",
        ctx.briefing_version,
        &verdict_state,
        &ctx.occurred_at,
        next_event_id()?,
    )?);

    let ledger_state = DurableMandateResource::Ledger {
        version: ctx.briefing_version,
        supersedes: current_ledger.map(|(l, _, _, _)| l.artifact_id.clone()),
        ledger: Box::new(bundle.ledger.clone()),
    };
    trailing_creates.push(build_artifact_trailing_create(
        room_id,
        actor_principal_id,
        format!("{lead_operation}.ledger"),
        idempotency_key,
        fingerprint,
        &bundle.ledger.artifact_id,
        "ledger",
        ctx.briefing_version,
        &ledger_state,
        &ctx.occurred_at,
        next_event_id()?,
    )?);

    Ok((lead_create, updates, trailing_creates))
}

fn validate_generated_bundle(
    bundle: &GeneratedRebriefBundle,
    ctx: &RebriefContext,
) -> Result<(), MandateError> {
    if bundle.mandate.kind != "mandate" || bundle.mandate.status != "current" {
        return Err(MandateError::CorruptState(
            "generated mandate must have kind=mandate and status=current".to_string(),
        ));
    }
    if bundle.mandate.room_id != ctx.room_id
        || bundle.book.room_id != ctx.room_id
        || bundle.briefing.room_id != ctx.room_id
        || bundle.verdict.room_id != ctx.room_id
        || bundle.ledger.room_id != ctx.room_id
    {
        return Err(MandateError::CorruptState(
            "generated bundle artifact room_id does not match context".to_string(),
        ));
    }
    if bundle.mandate.risk_band != ctx.mandate.risk_band.value()
        || bundle.mandate.horizon.as_deref() != Some(ctx.mandate.horizon.value())
        || bundle.mandate.coverage.as_deref() != Some(ctx.mandate.coverage.value())
    {
        return Err(MandateError::CorruptState(
            "generated mandate fields do not match requested MandateConfig".to_string(),
        ));
    }
    if bundle.briefing.kind != "briefing"
        || bundle.briefing.status != "current"
        || bundle.briefing.version != ctx.briefing_version
        || bundle.briefing.supersedes != ctx.prior_briefing_id
    {
        return Err(MandateError::CorruptState(
            "generated briefing version or supersedes link does not match context".to_string(),
        ));
    }
    if bundle.book.kind != "book"
        || bundle.book.status != "current"
        || bundle.verdict.kind != "verdict"
        || bundle.verdict.status != "current"
        || bundle.ledger.kind != "ledger"
        || bundle.ledger.status != "current"
    {
        return Err(MandateError::CorruptState(
            "generated re-briefing artifacts must have valid kinds and status=current".to_string(),
        ));
    }

    if bundle.contributions.is_empty() {
        return Err(MandateError::CorruptState(
            "generated re-briefing bundle must include at least one contribution".to_string(),
        ));
    }
    let mut seen_contribution_ids = BTreeSet::new();
    let mut min_order = ctx.next_contribution_order.max(1);
    for contribution in &bundle.contributions {
        if contribution.room_id != ctx.room_id {
            return Err(MandateError::CorruptState(
                "generated contribution room_id does not match context".to_string(),
            ));
        }
        if !seen_contribution_ids.insert(contribution.contribution_id.as_str()) {
            return Err(MandateError::CorruptState(
                "generated bundle contains duplicate contribution_id".to_string(),
            ));
        }
        if contribution.order < min_order {
            return Err(MandateError::CorruptState(
                "generated contribution order must be strictly monotonic".to_string(),
            ));
        }
        min_order = contribution.order.checked_add(1).ok_or_else(|| {
            MandateError::CorruptState(
                "generated contribution order reached u64::MAX and cannot advance".to_string(),
            )
        })?;
    }

    let mut seen_evidence_ids = BTreeSet::new();
    for item in &bundle.evidence {
        if item.room_id != ctx.room_id {
            return Err(MandateError::CorruptState(
                "generated evidence room_id does not match context".to_string(),
            ));
        }
        if !seen_evidence_ids.insert(item.evidence_id.as_str()) {
            return Err(MandateError::CorruptState(
                "generated bundle contains duplicate evidence_id".to_string(),
            ));
        }
    }

    for cid in &bundle.briefing.contribution_ids {
        if !seen_contribution_ids.contains(cid.as_str()) {
            return Err(MandateError::CorruptState(format!(
                "generated briefing references unknown contribution_id {cid}"
            )));
        }
    }
    for eid in &bundle.briefing.evidence_ids {
        if !seen_evidence_ids.contains(eid.as_str()) {
            return Err(MandateError::CorruptState(format!(
                "generated briefing references unknown evidence_id {eid}"
            )));
        }
    }
    for contribution in &bundle.contributions {
        for eid in &contribution.evidence_ids {
            if !seen_evidence_ids.contains(eid.as_str()) {
                return Err(MandateError::CorruptState(format!(
                    "generated contribution references unknown evidence_id {eid}"
                )));
            }
        }
    }
    for dissent in &bundle.verdict.dissent {
        for eid in &dissent.evidence_ids {
            if !seen_evidence_ids.contains(eid.as_str()) {
                return Err(MandateError::CorruptState(format!(
                    "generated dissent references unknown evidence_id {eid}"
                )));
            }
        }
    }
    if let Some(entries) = bundle.ledger.provenance_entries.as_ref() {
        for entry in entries {
            for eid in &entry.evidence_ids {
                if !seen_evidence_ids.contains(eid.as_str()) {
                    return Err(MandateError::CorruptState(format!(
                        "generated provenance entry references unknown evidence_id {eid}"
                    )));
                }
            }
        }
    }

    if let Some(entries) = bundle.ledger.provenance_entries.as_ref() {
        let flagged = entries
            .iter()
            .filter(|entry| entry.status == "flag")
            .count();
        if bundle.ledger.conflict_count != Some(flagged) {
            return Err(MandateError::CorruptState(
                "generated ledger conflict_count does not match flagged provenance entries"
                    .to_string(),
            ));
        }
        if entries
            .iter()
            .enumerate()
            .any(|(idx, entry)| entry.status == "flag" && idx >= 3)
        {
            return Err(MandateError::CorruptState(
                "generated ledger placed a flagged provenance entry outside the top 3 rows"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

fn build_mandate_artifact(
    artifact_id: &str,
    room_id: &str,
    config: MandateConfig,
    created_at: &str,
    cap_status: &str,
    cap_detail: &str,
    drift: &terminalq_finance::PortfolioDrift,
) -> MandateArtifact {
    let eq_status = if drift.equity_drift_tenths_pct > 0 {
        "Overweight"
    } else if drift.equity_drift_tenths_pct < 0 {
        "Underweight"
    } else {
        "On target"
    };
    let fi_target_tenths = i64::from(drift.target_mix.fixed_income_pct) * 10;
    let fi_diff = drift.fixed_income_tenths_pct - fi_target_tenths;
    let fi_status = if fi_diff > 0 {
        "Overweight"
    } else if fi_diff < 0 {
        "Underweight"
    } else {
        "On target"
    };
    let cash_target_tenths = i64::from(drift.target_mix.cash_pct) * 10;
    let cash_diff = drift.cash_tenths_pct - cash_target_tenths;
    let cash_status = if cash_diff.abs() <= 10 {
        "On target"
    } else if cash_diff > 0 {
        "Overweight"
    } else {
        "Underweight"
    };

    MandateArtifact {
        artifact_id: artifact_id.to_string(),
        room_id: room_id.to_string(),
        kind: "mandate".to_string(),
        revision: 1,
        created_at: created_at.to_string(),
        mandate_text: format!(
            "{} synthetic mandate: {}% single-name equity cap, {} horizon, {} coverage.",
            config.risk_band.label(),
            config.cap_pct(),
            config.horizon.label(),
            config.coverage.label()
        ),
        risk_band: config.risk_band.value().to_string(),
        cap: MandateCap {
            max_weight_pct: f64::from(config.cap_pct()),
            cap_label: "Single-name cap".to_string(),
            cap_status: cap_status.to_string(),
            cap_detail: cap_detail.to_string(),
        },
        targets: vec![
            MandateTarget {
                target_id: "target_equity_001".to_string(),
                label: "Equity".to_string(),
                target_pct: f64::from(drift.target_mix.equity_pct),
                target_display: format!("{}%", drift.target_mix.equity_pct),
                status_label: eq_status.to_string(),
                detail: format!(
                    "{} actual vs {}.0% target ({}).",
                    format_tenths_pct(drift.equity_tenths_pct),
                    drift.target_mix.equity_pct,
                    drift.equity_drift_display
                ),
            },
            MandateTarget {
                target_id: "target_fi_001".to_string(),
                label: "Fixed income".to_string(),
                target_pct: f64::from(drift.target_mix.fixed_income_pct),
                target_display: format!("{}%", drift.target_mix.fixed_income_pct),
                status_label: fi_status.to_string(),
                detail: format!(
                    "{} actual vs {}.0% target ({}).",
                    format_tenths_pct(drift.fixed_income_tenths_pct),
                    drift.target_mix.fixed_income_pct,
                    format_signed_pts(fi_diff)
                ),
            },
            MandateTarget {
                target_id: "target_cash_001".to_string(),
                label: "Cash".to_string(),
                target_pct: f64::from(drift.target_mix.cash_pct),
                target_display: format!("{}%", drift.target_mix.cash_pct),
                status_label: cash_status.to_string(),
                detail: format!(
                    "{} actual vs {}.0% target.",
                    format_tenths_pct(drift.cash_tenths_pct),
                    drift.target_mix.cash_pct
                ),
            },
        ],
        status: "current".to_string(),
        horizon: Some(config.horizon.value().to_string()),
        coverage: Some(config.coverage.value().to_string()),
        summary: Some(config.summary()),
        options: Some(MandateConfig::options()),
    }
}

fn synthesize_default_mandate(
    room_id: &str,
    config: MandateConfig,
    created_at: &str,
) -> Result<MandateArtifact, MandateError> {
    let mut portfolio = value_demo_book();
    let cap_eval = apply_cap_policy(&mut portfolio, config.risk_band)
        .map_err(|error| MandateError::CorruptState(error.to_string()))?;
    let drift = compute_portfolio_drift(&portfolio, TargetMix::demo_default())
        .map_err(|error| MandateError::CorruptState(error.to_string()))?;
    let cap_detail = cap_eval
        .book_cap_status
        .as_ref()
        .map(|s| s.text.clone())
        .unwrap_or_else(|| "No cap-eligible holdings evaluated.".to_string());
    let cap_status = cap_eval
        .book_cap_status
        .as_ref()
        .map(|s| s.status.mandate_cap_status())
        .unwrap_or("not_evaluated");
    Ok(build_mandate_artifact(
        "mandate_nw_default",
        room_id,
        config,
        created_at,
        cap_status,
        &cap_detail,
        &drift,
    ))
}

fn bot_author(principal_id: &str, display_name: &str, handle: &str) -> PrincipalAttribution {
    PrincipalAttribution {
        principal_id: principal_id.to_string(),
        kind: "bot".to_string(),
        display_name: display_name.to_string(),
        handle: Some(handle.to_string()),
    }
}

fn update_request_fingerprint(
    validated: &ValidatedUpdateCommand,
) -> Result<RequestFingerprint, MandateError> {
    let payload = serde_json::to_vec(&json!({
        "room_id": validated.room_id.as_str(),
        "risk_band": validated.risk_band.map(RiskBand::value),
        "horizon": validated.horizon.map(Horizon::value),
        "coverage": validated.coverage.map(Coverage::value),
        "expected_revision": validated.expected_revision,
    }))
    .map_err(|error| MandateError::CorruptState(error.to_string()))?;
    Ok(RequestFingerprint::from_bytes(payload))
}

fn seed_request_fingerprint(
    room_id: &str,
    mandate: MandateConfig,
) -> Result<RequestFingerprint, MandateError> {
    let payload = serde_json::to_vec(&json!({
        "room_id": room_id,
        "risk_band": mandate.risk_band.value(),
        "horizon": mandate.horizon.value(),
        "coverage": mandate.coverage.value(),
    }))
    .map_err(|error| MandateError::CorruptState(error.to_string()))?;
    Ok(RequestFingerprint::from_bytes(payload))
}

fn deterministic_suffix(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    operation: &str,
    idempotency_key: &str,
) -> String {
    let digest = Sha256::digest(
        format!(
            "{}\0{}\0{}\0{}",
            room_id.as_str(),
            actor_principal_id.as_str(),
            operation,
            idempotency_key
        )
        .as_bytes(),
    );
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn deterministic_unkeyed_suffix(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    room_revision: u64,
    next_version: u64,
    fingerprint: &RequestFingerprint,
    occurred_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(actor_principal_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(MANDATE_UPDATE_OPERATION.as_bytes());
    hasher.update(b"\0");
    hasher.update(room_revision.to_le_bytes());
    hasher.update(next_version.to_le_bytes());
    hasher.update(fingerprint.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn synthesize_auto_idempotency_key(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    room_revision: u64,
    next_version: u64,
    fingerprint: &RequestFingerprint,
    occurred_at: &str,
) -> Result<IdempotencyKey, MandateError> {
    let nonce = AUTO_IDEMPOTENCY_NONCE.fetch_add(1, Ordering::Relaxed);
    let mut hasher = Sha256::new();
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(actor_principal_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(room_revision.to_le_bytes());
    hasher.update(next_version.to_le_bytes());
    hasher.update(nonce.to_le_bytes());
    hasher.update(fingerprint.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest[..10]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    IdempotencyKey::parse(format!("auto-mandate-{hex}")).map_err(|_| {
        MandateError::CorruptState("synthesized auto idempotency key is invalid".to_string())
    })
}

fn deserialize_non_null_optional_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    bool::deserialize(deserializer).map(Some)
}

fn parse_resource_id(value: &str) -> Result<ResourceId, MandateError> {
    ResourceId::parse(value)
        .ok()
        .filter(|id| is_contract_identifier(id.as_str()))
        .ok_or_else(|| {
            MandateError::CorruptState(format!("invalid contract resource identifier: {value}"))
        })
}

fn is_contract_identifier(value: &str) -> bool {
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    let valid_prefix = prefix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && prefix
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    let valid_suffix = suffix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && suffix.chars().all(|ch| {
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-')
        });
    valid_prefix && valid_suffix
}

fn validate_utc_timestamp(value: &str) -> Result<(), MandateError> {
    let bytes = value.as_bytes();
    let valid_shape = bytes.len() >= 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[bytes.len() - 1] == b'Z'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
            .iter()
            .all(|&idx| bytes[idx].is_ascii_digit())
        && (bytes.len() == 20
            || (bytes.len() >= 22
                && bytes[19] == b'.'
                && bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit)));
    if !valid_shape {
        return Err(MandateError::CorruptState(
            "mandate timestamp must be canonical RFC 3339 UTC ending in Z".to_string(),
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| {
        MandateError::CorruptState("mandate timestamp is not valid RFC 3339".to_string())
    })?;
    if parsed.offset().local_minus_utc() != 0 {
        return Err(MandateError::CorruptState(
            "mandate timestamp must be UTC".to_string(),
        ));
    }
    Ok(())
}

fn compute_mandate_room_rebrief_comparison(
    room_state: &NightWireMandateRoomState,
    active_config: MandateConfig,
    bundle: &GeneratedRebriefBundle,
    ctx: &RebriefContext,
) -> Result<Option<RebriefComparisonSummary>, MandateError> {
    let Some(prior_briefing) = room_state.current_briefing() else {
        return Ok(None);
    };
    if prior_briefing.version < 1
        || bundle.briefing.version < 2
        || bundle.briefing.version <= prior_briefing.version
    {
        return Ok(None);
    }

    let prev_mandate_summary = room_state
        .current_mandate()
        .and_then(|m| m.mandate.summary.clone())
        .unwrap_or_else(|| active_config.summary());
    let prev_verdict = room_state.current_verdict();
    let prev_book = room_state.current_book();
    let prev_cap_breach = prev_book
        .and_then(|b| b.cap_status.as_ref().map(|c| c.text.clone()))
        .or_else(|| {
            room_state
                .current_mandate()
                .map(|m| m.mandate.cap.cap_detail.clone())
        })
        .unwrap_or_else(|| "Within cap".to_string());
    let prev_cap_over = prev_book
        .and_then(|b| b.cap_status.as_ref().and_then(|c| c.over_pts))
        .and_then(float_pts_to_tenths_i64);
    let prev_dissent = prev_verdict
        .and_then(|v| v.dissent.first().map(|d| d.position.clone()))
        .unwrap_or_else(|| "No dissent recorded".to_string());

    let previous_fields = RebriefBriefingFields {
        mandate_summary: prev_mandate_summary,
        risk_band: Some(active_config.risk_band),
        stance_label: prev_verdict
            .and_then(|v| {
                v.stance_label
                    .clone()
                    .or_else(|| Some(v.verdict_code.clone()))
            })
            .unwrap_or_else(|| "HOLD & TRIM".to_string()),
        move_summary: prev_verdict
            .and_then(|v| v.move_summary.clone())
            .unwrap_or_default(),
        window_label: prev_verdict
            .and_then(|v| v.window_label.clone())
            .unwrap_or_default(),
        cap_breach_summary: prev_cap_breach,
        cap_over_tenths_pct: prev_cap_over,
        dissent_summary: prev_dissent,
    };

    let curr_cap_breach = bundle
        .book
        .cap_status
        .as_ref()
        .map(|c| c.text.clone())
        .unwrap_or_else(|| bundle.mandate.cap.cap_detail.clone());
    let curr_cap_over = bundle
        .book
        .cap_status
        .as_ref()
        .and_then(|c| c.over_pts)
        .and_then(float_pts_to_tenths_i64);
    let curr_dissent = bundle
        .verdict
        .dissent
        .first()
        .map(|d| d.position.clone())
        .unwrap_or_else(|| "No dissent recorded".to_string());

    let current_fields = RebriefBriefingFields {
        mandate_summary: bundle
            .mandate
            .summary
            .clone()
            .unwrap_or_else(|| ctx.mandate.summary()),
        risk_band: Some(ctx.mandate.risk_band),
        stance_label: bundle
            .verdict
            .stance_label
            .clone()
            .unwrap_or_else(|| bundle.verdict.verdict_code.clone()),
        move_summary: bundle.verdict.move_summary.clone().unwrap_or_default(),
        window_label: bundle.verdict.window_label.clone().unwrap_or_default(),
        cap_breach_summary: curr_cap_breach,
        cap_over_tenths_pct: curr_cap_over,
        dissent_summary: curr_dissent,
    };

    let meta = RebriefComparisonMetadata {
        comparison_id: None,
        room_id: &ctx.room_id,
        previous_briefing_artifact_id: &prior_briefing.artifact_id,
        current_briefing_artifact_id: &bundle.briefing.artifact_id,
        previous_version: prior_briefing.version,
        current_version: bundle.briefing.version,
        mandate_artifact_id: &bundle.mandate.artifact_id,
        created_at: &ctx.occurred_at,
    };

    compute_rebrief_comparison_summary(&meta, &previous_fields, &current_fields)
        .map(Some)
        .map_err(|error| MandateError::CorruptState(error.to_string()))
}

fn float_pts_to_tenths_i64(pts: f64) -> Option<i64> {
    if !pts.is_finite() {
        return None;
    }
    let scaled = (pts * 10.0).round();
    if !scaled.is_finite()
        || !(-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&scaled)
    {
        return None;
    }
    format!("{scaled:.0}").parse::<i64>().ok()
}

fn map_mutation_error(error: MutationError) -> MandateError {
    match error {
        MutationError::RoomNotFound => MandateError::RoomNotFound,
        MutationError::ActorNotRoomMember => MandateError::ActorNotRoomMember,
        MutationError::IdempotencyConflict => MandateError::Conflict {
            code: MandateConflictCode::ConflictingIdempotencyKey,
            detail: "idempotency key was reused for a different mandate update payload".to_string(),
        },
        MutationError::StaleRevision { expected, actual } => MandateError::Conflict {
            code: MandateConflictCode::StaleRevision,
            detail: format!("stale room revision: expected {expected}, actual {actual}"),
        },
        MutationError::StaleRevisionAboveRange { expected, actual } => MandateError::Conflict {
            code: MandateConflictCode::StaleRevision,
            detail: format!("stale room revision: expected {expected}, actual {actual}"),
        },
        other => MandateError::Persistence(other),
    }
}
