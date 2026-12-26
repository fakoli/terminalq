//! Durable sanitized `tool_calls` receipts, atomic `toolcall.status` events,
//! linked redacted audit entries and monotonic post-revocation redaction
//! (`terminalq-03-runtime:T311`, R009, R010, R017).

#![forbid(unsafe_code)]

use crate::bot_runs::{
    BotRunStoreError, EventCauseKind, ExecutionMode, append_validated_runtime_event_tx,
};
use crate::runtime_audit::{
    RecordRuntimeAuditCommand, RuntimeAuditActionKind, RuntimeAuditStoreError,
    RuntimePolicyDecision, WITHHELD_AFTER_REVOCATION_SUMMARY, append_runtime_audit_record_tx,
    is_active_room_member_tx, parse_rfc3339_utc_epoch_ms, validate_safe_public_text,
};
use crate::runtime_bots::{
    RuntimeConflictCode, RuntimeValidationError, is_valid_contract_identifier, principal_kind_tx,
    room_exists_tx, validate_utc_timestamp,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::BTreeSet;
use std::fmt;
use terminalq_domain::approval::{ApprovalId, ApprovalStatus, CanonicalArgsDigest};
use terminalq_domain::bot::{BotId, BotVersion, ToolId, ToolVersion};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnId};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::room::{ResourceId, RoomId};

/// Maximum UTF-8 character length of `safe_input_summary` and `outcome_summary`.
pub const MAX_TOOL_CALL_SUMMARY_CHARS: usize = 500;
/// Maximum UTF-8 character length of each warning entry on a tool-call receipt.
pub const MAX_TOOL_CALL_WARNING_CHARS: usize = 240;
/// Maximum UTF-8 character length of `quota_bucket`.
pub const MAX_QUOTA_BUCKET_CHARS: usize = 64;
/// Maximum UTF-8 character length of `calculation_lineage.calculation_name`.
pub const MAX_CALCULATION_NAME_CHARS: usize = 128;
/// Maximum UTF-8 character length of `calculation_lineage.formula_summary`.
pub const MAX_FORMULA_SUMMARY_CHARS: usize = 400;
/// Safe input summary projected after revocation.
pub const REDACTED_INPUT_SUMMARY: &str = "[redacted after revocation]";

/// Lifecycle status of a brokered tool call matching `tool_calls.status` and OpenAPI `ToolCallStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Requested,
    AwaitingApproval,
    Authorized,
    Running,
    Completed,
    Denied,
    Failed,
    Cancelled,
    TimedOut,
    Uncertain,
}

impl ToolCallStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Authorized => "authorized",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Denied => "denied",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Uncertain => "uncertain",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "requested" => Some(Self::Requested),
            "awaiting_approval" => Some(Self::AwaitingApproval),
            "authorized" => Some(Self::Authorized),
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "denied" => Some(Self::Denied),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "timed_out" => Some(Self::TimedOut),
            "uncertain" => Some(Self::Uncertain),
            _ => None,
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::Denied
                | Self::Failed
                | Self::Cancelled
                | Self::TimedOut
                | Self::Uncertain
        )
    }

    pub const fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Requested => matches!(
                next,
                Self::AwaitingApproval
                    | Self::Authorized
                    | Self::Running
                    | Self::Denied
                    | Self::Failed
                    | Self::Cancelled
                    | Self::TimedOut
            ),
            Self::AwaitingApproval => matches!(
                next,
                Self::Authorized | Self::Denied | Self::Failed | Self::Cancelled | Self::TimedOut
            ),
            Self::Authorized => matches!(
                next,
                Self::Running | Self::Denied | Self::Failed | Self::Cancelled | Self::TimedOut
            ),
            Self::Running => matches!(
                next,
                Self::Completed
                    | Self::Denied
                    | Self::Failed
                    | Self::Cancelled
                    | Self::TimedOut
                    | Self::Uncertain
            ),
            Self::Completed
            | Self::Denied
            | Self::Failed
            | Self::Cancelled
            | Self::TimedOut
            | Self::Uncertain => false,
        }
    }
}

impl fmt::Display for ToolCallStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Container isolation backend recorded on a sanitized tool-call receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerIsolationBackend {
    Synthetic,
    Docker,
    Podman,
    AppleContainer,
}

/// Network egress policy enforced inside the isolated tool worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerNetworkEgress {
    None,
    BrokeredAllowlist,
}

/// Resource ceiling exceeded by an isolated tool worker, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerLimitExceeded {
    Cpu,
    Memory,
    Pids,
    Timeout,
    OutputBytes,
}

/// Sanitized container isolation receipt matching OpenAPI `WorkerIsolationReceipt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerIsolationReceiptRecord {
    pub backend: WorkerIsolationBackend,
    pub network_egress: WorkerNetworkEgress,
    pub read_only_root_fs: bool,
    #[serde(default)]
    pub limit_exceeded: Option<WorkerLimitExceeded>,
    #[serde(default)]
    pub vault_ref: Option<String>,
}

impl WorkerIsolationReceiptRecord {
    pub fn synthetic_default() -> Self {
        Self {
            backend: WorkerIsolationBackend::Synthetic,
            network_egress: WorkerNetworkEgress::None,
            read_only_root_fs: true,
            limit_exceeded: None,
            vault_ref: None,
        }
    }

    pub fn validate(&self) -> Result<(), RuntimeValidationError> {
        if !self.read_only_root_fs {
            return Err(RuntimeValidationError::new(
                "isolation.read_only_root_fs",
                "isolation_required",
                "worker isolation requires read_only_root_fs = true",
            ));
        }
        if let Some(ref vault_ref) = self.vault_ref {
            if !is_valid_contract_identifier(vault_ref) {
                return Err(RuntimeValidationError::new(
                    "isolation.vault_ref",
                    "invalid_identifier",
                    "isolation.vault_ref must be an opaque contract identifier, never a credential",
                ));
            }
        }
        Ok(())
    }
}

/// Resource, duration and quota summary matching OpenAPI `ToolCallCostSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallCostSummaryRecord {
    pub tokens_used: u64,
    pub duration_ms: u64,
    pub estimated_cost_micros: u64,
    pub currency: String,
    #[serde(default)]
    pub quota_bucket: Option<String>,
}

impl Default for ToolCallCostSummaryRecord {
    fn default() -> Self {
        Self {
            tokens_used: 0,
            duration_ms: 0,
            estimated_cost_micros: 0,
            currency: "USD".to_owned(),
            quota_bucket: None,
        }
    }
}

impl ToolCallCostSummaryRecord {
    pub fn validate(&self) -> Result<(), RuntimeValidationError> {
        if self.tokens_used > i64::MAX as u64
            || self.duration_ms > i64::MAX as u64
            || self.estimated_cost_micros > i64::MAX as u64
        {
            return Err(RuntimeValidationError::new(
                "cost",
                "integer_overflow",
                "cost counters must fit non-negative SQLite integers",
            ));
        }
        if self.currency.len() != 3 || !self.currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(RuntimeValidationError::new(
                "cost.currency",
                "invalid_currency",
                "currency must be a 3-letter uppercase ISO code",
            ));
        }
        if let Some(ref bucket) = self.quota_bucket {
            validate_safe_public_text(bucket, "cost.quota_bucket", MAX_QUOTA_BUCKET_CHARS)?;
        }
        Ok(())
    }
}

/// Deterministic calculation lineage matching OpenAPI `CalculationLineage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalculationLineageRecord {
    pub calculation_id: String,
    pub calculation_name: String,
    pub calculation_version: String,
    pub input_evidence_ids: Vec<String>,
    pub formula_summary: String,
    pub inputs_digest: String,
    pub computed_at: String,
}

impl CalculationLineageRecord {
    pub fn validate(&self) -> Result<(), RuntimeValidationError> {
        if !is_valid_contract_identifier(&self.calculation_id) {
            return Err(RuntimeValidationError::new(
                "calculation_lineage.calculation_id",
                "invalid_identifier",
                "calculation_id must be a valid contract identifier",
            ));
        }
        validate_safe_public_text(
            &self.calculation_name,
            "calculation_lineage.calculation_name",
            MAX_CALCULATION_NAME_CHARS,
        )?;
        ToolVersion::parse(&self.calculation_version).map_err(|_| {
            RuntimeValidationError::new(
                "calculation_lineage.calculation_version",
                "invalid_tool_version",
                "calculation_version must match ToolVersion syntax",
            )
        })?;
        if self.input_evidence_ids.is_empty() {
            return Err(RuntimeValidationError::new(
                "calculation_lineage.input_evidence_ids",
                "empty_inputs",
                "calculation_lineage requires at least one input_evidence_id",
            ));
        }
        let mut seen = BTreeSet::new();
        for ev in &self.input_evidence_ids {
            if !is_valid_contract_identifier(ev) || !seen.insert(ev.as_str()) {
                return Err(RuntimeValidationError::new(
                    "calculation_lineage.input_evidence_ids",
                    "invalid_evidence_id",
                    "input_evidence_ids must be unique valid contract identifiers",
                ));
            }
        }
        validate_safe_public_text(
            &self.formula_summary,
            "calculation_lineage.formula_summary",
            MAX_FORMULA_SUMMARY_CHARS,
        )?;
        CanonicalArgsDigest::parse(&self.inputs_digest).map_err(|_| {
            RuntimeValidationError::new(
                "calculation_lineage.inputs_digest",
                "invalid_digest",
                "inputs_digest must be a 64-character lowercase SHA-256 hex digest",
            )
        })?;
        validate_utc_timestamp(&self.computed_at, "calculation_lineage.computed_at")?;
        Ok(())
    }
}

/// Persisted sanitized tool-call receipt matching OpenAPI `ToolCallReceipt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallReceiptRecord {
    pub tool_call_id: String,
    pub run_id: String,
    pub turn_id: String,
    pub room_id: String,
    pub bot_id: String,
    pub bot_version: u32,
    pub tool_id: String,
    pub tool_version: String,
    pub status: ToolCallStatus,
    pub revision: u64,
    pub execution_generation: u64,
    pub execution_mode: ExecutionMode,
    pub canonical_args_digest: String,
    pub safe_input_summary: String,
    pub outcome_summary: Option<String>,
    pub approval_id: Option<String>,
    pub approval_status: Option<String>,
    pub evidence_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calculation_lineage: Option<CalculationLineageRecord>,
    pub isolation: WorkerIsolationReceiptRecord,
    pub cost: ToolCallCostSummaryRecord,
    pub post_revocation_redacted: bool,
    pub warnings: Vec<String>,
    pub requested_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

impl ToolCallReceiptRecord {
    fn apply_post_revocation_projection(&mut self) {
        self.post_revocation_redacted = true;
        self.safe_input_summary = REDACTED_INPUT_SUMMARY.to_owned();
        self.outcome_summary = Some(WITHHELD_AFTER_REVOCATION_SUMMARY.to_owned());
        self.evidence_ids.clear();
        self.calculation_lineage = None;
        self.warnings.clear();
        self.isolation.vault_ref = None;
    }
}

/// Command to persist a new sanitized tool-call receipt in `requested` or `awaiting_approval` status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateToolCallCommand {
    pub tool_call_id: ResourceId,
    pub run_id: BotRunId,
    pub turn_id: TurnId,
    pub room_id: RoomId,
    pub bot_id: BotId,
    pub bot_version: BotVersion,
    pub tool_id: ToolId,
    pub tool_version: ToolVersion,
    pub initial_status: ToolCallStatus,
    pub execution_generation: ExecutionGeneration,
    pub execution_mode: ExecutionMode,
    pub canonical_args_digest: CanonicalArgsDigest,
    pub safe_input_summary: String,
    pub outcome_summary: Option<String>,
    pub isolation: WorkerIsolationReceiptRecord,
    pub cost: ToolCallCostSummaryRecord,
    pub warnings: Vec<String>,
    pub actor_principal_id: Option<PrincipalId>,
    pub requested_at: String,
}

/// Command to transition a persisted tool-call receipt to a new lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionToolCallCommand {
    pub room_id: RoomId,
    pub tool_call_id: ResourceId,
    pub expected_revision: Revision,
    pub expected_execution_generation: ExecutionGeneration,
    pub next_status: ToolCallStatus,
    pub outcome_summary: Option<String>,
    pub approval_id: Option<ApprovalId>,
    pub evidence_ids: Vec<ResourceId>,
    pub calculation_lineage: Option<CalculationLineageRecord>,
    pub isolation: Option<WorkerIsolationReceiptRecord>,
    pub cost: Option<ToolCallCostSummaryRecord>,
    pub warnings: Option<Vec<String>>,
    pub actor_principal_id: Option<PrincipalId>,
    pub occurred_at: String,
}

/// Command to monotonically redact a tool-call receipt after revocation while
/// preserving historical attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkToolCallRedactedCommand {
    pub room_id: RoomId,
    pub tool_call_id: ResourceId,
    pub actor_principal_id: PrincipalId,
    pub expected_revision: Option<Revision>,
    pub reason: String,
    pub occurred_at: String,
}

/// Controlled failures returned by [`ToolCallStore`].
#[derive(Debug)]
pub enum ToolCallStoreError {
    Validation(Vec<RuntimeValidationError>),
    Conflict {
        code: RuntimeConflictCode,
        detail: String,
    },
    Forbidden(String),
    NotFound(String),
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for ToolCallStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(f, "tool call validation failed ({} error(s))", errors.len())
            }
            Self::Conflict { code, detail } => write!(f, "tool call conflict ({code}): {detail}"),
            Self::Forbidden(detail) => write!(f, "forbidden: {detail}"),
            Self::NotFound(detail) => write!(f, "not found: {detail}"),
            Self::Storage(error) => write!(f, "tool call storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt tool call data: {detail}"),
        }
    }
}

impl std::error::Error for ToolCallStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for ToolCallStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<BotRunStoreError> for ToolCallStoreError {
    fn from(error: BotRunStoreError) -> Self {
        match error {
            BotRunStoreError::Validation(errs) => Self::Validation(errs),
            BotRunStoreError::Conflict { code, detail } => Self::Conflict { code, detail },
            BotRunStoreError::Forbidden(detail) => Self::Forbidden(detail),
            BotRunStoreError::NotFound(detail) => Self::NotFound(detail),
            BotRunStoreError::Storage(err) => Self::Storage(err),
            BotRunStoreError::CorruptData(msg) => Self::CorruptData(msg),
            BotRunStoreError::Domain(err) => Self::Conflict {
                code: RuntimeConflictCode::BindingMismatch,
                detail: err.to_string(),
            },
        }
    }
}

impl From<RuntimeAuditStoreError> for ToolCallStoreError {
    fn from(error: RuntimeAuditStoreError) -> Self {
        match error {
            RuntimeAuditStoreError::Validation(errs) => Self::Validation(errs),
            RuntimeAuditStoreError::Conflict { code, detail } => Self::Conflict { code, detail },
            RuntimeAuditStoreError::Forbidden(detail) => Self::Forbidden(detail),
            RuntimeAuditStoreError::NotFound(detail) => Self::NotFound(detail),
            RuntimeAuditStoreError::Storage(err) => Self::Storage(err),
            RuntimeAuditStoreError::CorruptData(msg) => Self::CorruptData(msg),
        }
    }
}

#[derive(sqlx::FromRow)]
struct ToolCallRow {
    tool_call_id: String,
    run_id: String,
    turn_id: String,
    room_id: String,
    bot_id: String,
    bot_version: i64,
    tool_id: String,
    tool_version: String,
    status: String,
    revision: i64,
    execution_generation: i64,
    execution_mode: String,
    canonical_args_digest: String,
    safe_input_summary: String,
    outcome_summary: Option<String>,
    approval_id: Option<String>,
    approval_status: Option<String>,
    evidence_ids_json: String,
    calculation_lineage_json: Option<String>,
    isolation_json: String,
    tokens_used: i64,
    duration_ms: i64,
    estimated_cost_micros: i64,
    currency: String,
    quota_bucket: Option<String>,
    post_revocation_redacted: i64,
    warnings_json: String,
    requested_at: String,
    started_at: Option<String>,
    completed_at: Option<String>,
}

const TOOL_CALL_SELECT_COLUMNS: &str = "tc.tool_call_id, tc.run_id, tc.turn_id, tc.room_id, \
    tc.bot_id, tc.bot_version, tc.tool_id, tc.tool_version, tc.status, tc.revision, \
    tc.execution_generation, tc.execution_mode, tc.canonical_args_digest, tc.safe_input_summary, \
    tc.outcome_summary, tc.approval_id, a.status AS approval_status, tc.evidence_ids_json, \
    tc.calculation_lineage_json, tc.isolation_json, tc.tokens_used, tc.duration_ms, \
    tc.estimated_cost_micros, tc.currency, tc.quota_bucket, tc.post_revocation_redacted, \
    tc.warnings_json, tc.requested_at, tc.started_at, tc.completed_at";

/// Cloneable SQLite store for sanitized `tool_calls` receipts and `toolcall.status` events.
#[derive(Debug, Clone)]
pub struct ToolCallStore {
    pool: SqlitePool,
}

impl ToolCallStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Creates a sanitized tool-call receipt, emits a `toolcall.status` durable
    /// event and appends a linked redacted audit entry in one `BEGIN IMMEDIATE`
    /// transaction. Rejects raw streams, prompts, private reasoning, credentials,
    /// disabled manifests and stale run generations.
    pub async fn create_tool_call(
        &self,
        cmd: CreateToolCallCommand,
    ) -> Result<ToolCallReceiptRecord, ToolCallStoreError> {
        let mut errors = Vec::new();
        if !is_valid_contract_identifier(cmd.tool_call_id.as_str()) {
            errors.push(RuntimeValidationError::new(
                "tool_call_id",
                "invalid_identifier",
                "tool_call_id must be a valid contract identifier",
            ));
        }
        if !matches!(
            cmd.initial_status,
            ToolCallStatus::Requested
                | ToolCallStatus::AwaitingApproval
                | ToolCallStatus::Authorized
                | ToolCallStatus::Denied
        ) {
            errors.push(RuntimeValidationError::new(
                "initial_status",
                "invalid_initial_status",
                "initial_status must be requested, awaiting_approval, authorized or denied",
            ));
        }
        let safe_input_summary = match validate_safe_public_text(
            &cmd.safe_input_summary,
            "safe_input_summary",
            MAX_TOOL_CALL_SUMMARY_CHARS,
        ) {
            Ok(trimmed) => trimmed,
            Err(err) => {
                errors.push(err);
                String::new()
            }
        };
        let outcome_summary = match cmd.outcome_summary.as_deref() {
            Some(outcome) => match validate_safe_public_text(
                outcome,
                "outcome_summary",
                MAX_TOOL_CALL_SUMMARY_CHARS,
            ) {
                Ok(trimmed) => Some(trimmed),
                Err(err) => {
                    errors.push(err);
                    None
                }
            },
            None => None,
        };
        if let Err(err) = cmd.isolation.validate() {
            errors.push(err);
        }
        if let Err(err) = cmd.cost.validate() {
            errors.push(err);
        }
        let mut sanitized_warnings = Vec::with_capacity(cmd.warnings.len());
        for warning in &cmd.warnings {
            match validate_safe_public_text(warning, "warnings", MAX_TOOL_CALL_WARNING_CHARS) {
                Ok(trimmed) => sanitized_warnings.push(trimmed),
                Err(err) => {
                    errors.push(err);
                    break;
                }
            }
        }
        if let Err(err) = validate_utc_timestamp(&cmd.requested_at, "requested_at") {
            errors.push(err);
        }
        if !errors.is_empty() {
            return Err(ToolCallStoreError::Validation(errors));
        }
        let mut cmd = cmd;
        cmd.safe_input_summary = safe_input_summary;
        cmd.outcome_summary = outcome_summary;
        cmd.warnings = sanitized_warnings;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tool_calls WHERE tool_call_id = ?)")
                .bind(cmd.tool_call_id.as_str())
                .fetch_one(&mut *tx)
                .await?;
        if exists {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::VersionAlreadyExists,
                detail: format!("tool call {} already exists", cmd.tool_call_id),
            });
        }

        // Verify owning BotRun is active and matches bot_id, bot_version, mode and generation.
        type RunBindingRow = (String, i64, String, String, i64, String, i64);
        let run_row: Option<RunBindingRow> = sqlx::query_as(
            "SELECT bot_id, bot_version, execution_mode, status, execution_generation,
                    initiating_principal_id, policy_revision
             FROM bot_runs
             WHERE run_id = ? AND turn_id = ? AND room_id = ?",
        )
        .bind(cmd.run_id.as_str())
        .bind(cmd.turn_id.as_str())
        .bind(cmd.room_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((
            run_bot_id,
            run_bot_version,
            run_mode,
            run_status,
            run_generation,
            initiating_principal_id,
            run_policy_revision,
        )) = run_row
        else {
            return Err(ToolCallStoreError::NotFound(format!(
                "bot run {} not found in room {}",
                cmd.run_id, cmd.room_id
            )));
        };

        if run_bot_id != cmd.bot_id.as_str()
            || run_bot_version != i64::from(cmd.bot_version.get())
            || run_mode != cmd.execution_mode.as_str()
        {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::BindingMismatch,
                detail: "tool call bot version or execution mode does not match owning bot run"
                    .to_owned(),
            });
        }
        if !matches!(
            run_status.as_str(),
            "queued" | "running" | "awaiting_approval"
        ) {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: format!(
                    "owning bot run {} is in terminal status {run_status}",
                    cmd.run_id
                ),
            });
        }
        if run_generation != cmd.execution_generation.as_i64() {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: format!(
                    "tool call generation {} does not match active run generation {}",
                    cmd.execution_generation.get(),
                    run_generation
                ),
            });
        }

        // Verify operator-approved ToolManifest exists and is enabled (except pre-denied receipts).
        let manifest_status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM tool_manifests WHERE tool_id = ? AND version = ?",
        )
        .bind(cmd.tool_id.as_str())
        .bind(cmd.tool_version.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        match manifest_status.as_deref() {
            None => {
                return Err(ToolCallStoreError::NotFound(format!(
                    "tool manifest {}@{} not found",
                    cmd.tool_id, cmd.tool_version
                )));
            }
            Some("disabled") if cmd.initial_status != ToolCallStatus::Denied => {
                return Err(ToolCallStoreError::Conflict {
                    code: RuntimeConflictCode::ToolDisabled,
                    detail: format!(
                        "tool manifest {}@{} is disabled",
                        cmd.tool_id, cmd.tool_version
                    ),
                });
            }
            Some("enabled" | "disabled") => {}
            Some(_) => {
                return Err(ToolCallStoreError::CorruptData(
                    "unknown tool_manifests status",
                ));
            }
        }

        let completed_at = if cmd.initial_status.is_terminal() {
            Some(cmd.requested_at.as_str())
        } else {
            None
        };
        let isolation_json = serde_json::to_string(&cmd.isolation)
            .map_err(|_| ToolCallStoreError::CorruptData("serialize isolation_json"))?;
        let warnings_json = serde_json::to_string(&cmd.warnings)
            .map_err(|_| ToolCallStoreError::CorruptData("serialize warnings_json"))?;

        sqlx::query(
            "INSERT INTO tool_calls (
                tool_call_id, run_id, turn_id, room_id, bot_id, bot_version,
                tool_id, tool_version, status, revision, execution_generation, execution_mode,
                canonical_args_digest, safe_input_summary, outcome_summary, approval_id,
                evidence_ids_json, calculation_lineage_json, isolation_json,
                tokens_used, duration_ms, estimated_cost_micros, currency, quota_bucket,
                post_revocation_redacted, warnings_json, requested_at, started_at, completed_at
             ) VALUES (
                ?, ?, ?, ?, ?, ?,
                ?, ?, ?, 1, ?, ?,
                ?, ?, ?, NULL,
                '[]', NULL, ?,
                ?, ?, ?, ?, ?,
                0, ?, ?, NULL, ?
             )",
        )
        .bind(cmd.tool_call_id.as_str())
        .bind(cmd.run_id.as_str())
        .bind(cmd.turn_id.as_str())
        .bind(cmd.room_id.as_str())
        .bind(cmd.bot_id.as_str())
        .bind(i64::from(cmd.bot_version.get()))
        .bind(cmd.tool_id.as_str())
        .bind(cmd.tool_version.as_str())
        .bind(cmd.initial_status.as_str())
        .bind(cmd.execution_generation.as_i64())
        .bind(cmd.execution_mode.as_str())
        .bind(cmd.canonical_args_digest.as_str())
        .bind(&cmd.safe_input_summary)
        .bind(cmd.outcome_summary.as_deref())
        .bind(&isolation_json)
        .bind(cmd.cost.tokens_used as i64)
        .bind(cmd.cost.duration_ms as i64)
        .bind(cmd.cost.estimated_cost_micros as i64)
        .bind(&cmd.cost.currency)
        .bind(cmd.cost.quota_bucket.as_deref())
        .bind(&warnings_json)
        .bind(&cmd.requested_at)
        .bind(completed_at)
        .execute(&mut *tx)
        .await?;

        let revision = Revision::new(1).expect("revision 1 is valid");
        let payload = json!({
            "tool_call_id": cmd.tool_call_id.as_str(),
            "run_id": cmd.run_id.as_str(),
            "turn_id": cmd.turn_id.as_str(),
            "bot_id": cmd.bot_id.as_str(),
            "tool_id": cmd.tool_id.as_str(),
            "tool_version": cmd.tool_version.as_str(),
            "status": cmd.initial_status.as_str(),
            "revision": revision.get(),
            "execution_generation": cmd.execution_generation.get(),
            "execution_mode": cmd.execution_mode.as_str(),
            "approval_id": Option::<&str>::None,
            "evidence_ids": Vec::<&str>::new(),
            "safe_input_summary": &cmd.safe_input_summary,
            "outcome_summary": cmd.outcome_summary.as_deref(),
        });
        append_validated_runtime_event_tx(
            &mut tx,
            &cmd.room_id,
            "toolcall.status",
            cmd.tool_call_id.as_str(),
            revision,
            EventCauseKind::System,
            cmd.actor_principal_id.as_ref(),
            &cmd.requested_at,
            &payload,
        )
        .await?;

        let audit_principal = PrincipalId::parse(initiating_principal_id)
            .map_err(|_| ToolCallStoreError::CorruptData("invalid initiating_principal_id"))?;
        let policy_revision = Revision::from_i64(run_policy_revision)
            .map_err(|_| ToolCallStoreError::CorruptData("invalid run policy_revision"))?;
        let (action_kind, policy_decision, outcome_code, default_summary) = match cmd.initial_status
        {
            ToolCallStatus::Requested => (
                RuntimeAuditActionKind::ToolCallRequested,
                RuntimePolicyDecision::Allow,
                "tool_call_requested",
                "Tool call requested.",
            ),
            ToolCallStatus::AwaitingApproval => (
                RuntimeAuditActionKind::ToolCallRequested,
                RuntimePolicyDecision::RequireApproval,
                "tool_call_awaiting_approval",
                "Tool call awaiting human approval.",
            ),
            ToolCallStatus::Authorized => (
                RuntimeAuditActionKind::ToolCallAuthorized,
                RuntimePolicyDecision::Allow,
                "tool_call_authorized",
                "Tool call authorized for isolated dispatch.",
            ),
            ToolCallStatus::Denied => (
                RuntimeAuditActionKind::ToolCallDenied,
                RuntimePolicyDecision::Deny,
                "tool_call_denied",
                "Tool call denied prior to dispatch.",
            ),
            _ => unreachable!("validated initial_status"),
        };
        append_runtime_audit_record_tx(
            &mut tx,
            RecordRuntimeAuditCommand {
                audit_event_id: None,
                room_id: Some(cmd.room_id.clone()),
                principal_id: audit_principal,
                authorizer_principal_id: None,
                bot_id: Some(cmd.bot_id.clone()),
                bot_version: Some(cmd.bot_version),
                run_id: Some(cmd.run_id.clone()),
                execution_generation: Some(cmd.execution_generation),
                tool_id: Some(cmd.tool_id.clone()),
                tool_version: Some(cmd.tool_version.clone()),
                tool_call_id: Some(cmd.tool_call_id.clone()),
                approval_id: None,
                action_kind,
                policy_decision,
                policy_revision,
                outcome_code: outcome_code.to_owned(),
                outcome_summary: cmd
                    .outcome_summary
                    .clone()
                    .unwrap_or_else(|| default_summary.to_owned()),
                occurred_at: cmd.requested_at.clone(),
            },
        )
        .await?;

        let receipt = load_tool_call_tx(&mut tx, &cmd.room_id, &cmd.tool_call_id).await?;
        tx.commit().await?;
        Ok(receipt)
    }

    /// Transitions a tool-call receipt to a valid next status, emits a
    /// `toolcall.status` durable event and appends a redacted audit record in
    /// one `BEGIN IMMEDIATE` transaction.
    pub async fn transition_tool_call(
        &self,
        cmd: TransitionToolCallCommand,
    ) -> Result<ToolCallReceiptRecord, ToolCallStoreError> {
        let mut errors = Vec::new();
        let validated_outcome = match cmd.outcome_summary.as_deref() {
            Some(outcome) => match validate_safe_public_text(
                outcome,
                "outcome_summary",
                MAX_TOOL_CALL_SUMMARY_CHARS,
            ) {
                Ok(trimmed) => Some(trimmed),
                Err(err) => {
                    errors.push(err);
                    None
                }
            },
            None => None,
        };
        if let Some(ref isolation) = cmd.isolation {
            if let Err(err) = isolation.validate() {
                errors.push(err);
            }
        }
        if let Some(ref cost) = cmd.cost {
            if let Err(err) = cost.validate() {
                errors.push(err);
            }
        }
        if let Some(ref lineage) = cmd.calculation_lineage {
            if let Err(err) = lineage.validate() {
                errors.push(err);
            }
        }
        let validated_warnings = if let Some(ref warnings) = cmd.warnings {
            let mut trimmed_warnings = Vec::with_capacity(warnings.len());
            for warning in warnings {
                match validate_safe_public_text(warning, "warnings", MAX_TOOL_CALL_WARNING_CHARS) {
                    Ok(trimmed) => trimmed_warnings.push(trimmed),
                    Err(err) => {
                        errors.push(err);
                        break;
                    }
                }
            }
            Some(trimmed_warnings)
        } else {
            None
        };
        let mut seen_evidence = BTreeSet::new();
        for ev in &cmd.evidence_ids {
            if !is_valid_contract_identifier(ev.as_str()) || !seen_evidence.insert(ev.as_str()) {
                errors.push(RuntimeValidationError::new(
                    "evidence_ids",
                    "invalid_evidence_ids",
                    "evidence_ids must be unique valid contract identifiers",
                ));
                break;
            }
        }
        if cmd.next_status == ToolCallStatus::Denied && !cmd.evidence_ids.is_empty() {
            errors.push(RuntimeValidationError::new(
                "evidence_ids",
                "denied_evidence_forbidden",
                "denied tool calls must not carry evidence_ids",
            ));
        }
        let (occurred_dt, _) = match parse_rfc3339_utc_epoch_ms(&cmd.occurred_at, "occurred_at") {
            Ok(pair) => pair,
            Err(err) => {
                errors.push(err);
                return Err(ToolCallStoreError::Validation(errors));
            }
        };
        if !errors.is_empty() {
            return Err(ToolCallStoreError::Validation(errors));
        }
        let mut cmd = cmd;
        cmd.outcome_summary = validated_outcome;
        cmd.warnings = validated_warnings;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = load_tool_call_tx(&mut tx, &cmd.room_id, &cmd.tool_call_id).await?;

        if current.revision != cmd.expected_revision.get() {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: format!(
                    "expected tool call revision {}, actual {}",
                    cmd.expected_revision.get(),
                    current.revision
                ),
            });
        }
        if current.execution_generation != cmd.expected_execution_generation.get() {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: format!(
                    "expected execution_generation {}, actual {}",
                    cmd.expected_execution_generation.get(),
                    current.execution_generation
                ),
            });
        }

        // Once marked post-revocation redacted, an active tool call cannot continue execution;
        // only terminal cancellation or denial is permitted (and durable events stay redacted).
        if current.post_revocation_redacted
            && !matches!(
                cmd.next_status,
                ToolCallStatus::Cancelled | ToolCallStatus::Denied
            )
        {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                detail:
                    "post-revocation redacted tool call may only transition to cancelled or denied"
                        .to_owned(),
            });
        }

        // Verify owning BotRun generation has not advanced past this tool call (e.g. cancelled/fenced).
        let (run_status, run_generation, initiating_principal_id, run_policy_revision): (
            String,
            i64,
            String,
            i64,
        ) = sqlx::query_as(
            "SELECT status, execution_generation, initiating_principal_id, policy_revision
             FROM bot_runs
             WHERE run_id = ? AND turn_id = ? AND room_id = ?",
        )
        .bind(&current.run_id)
        .bind(&current.turn_id)
        .bind(&current.room_id)
        .fetch_one(&mut *tx)
        .await?;
        if run_generation != cmd.expected_execution_generation.as_i64()
            || (!matches!(
                run_status.as_str(),
                "queued" | "running" | "awaiting_approval"
            ) && !matches!(
                cmd.next_status,
                ToolCallStatus::Cancelled | ToolCallStatus::Uncertain | ToolCallStatus::Denied
            ))
        {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: "owning bot run generation or lifecycle state prevents this tool-call transition"
                    .to_owned(),
            });
        }

        if !current.status.can_transition_to(cmd.next_status) {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: format!(
                    "cannot transition tool call from {} to {}",
                    current.status, cmd.next_status
                ),
            });
        }

        let (requested_dt, _) =
            parse_rfc3339_utc_epoch_ms(&current.requested_at, "requested_at")
                .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call requested_at"))?;
        if occurred_dt < requested_dt {
            return Err(ToolCallStoreError::Validation(vec![
                RuntimeValidationError::new(
                    "occurred_at",
                    "non_monotonic_timestamp",
                    "occurred_at must not precede requested_at",
                ),
            ]));
        }
        if let Some(ref existing_started_at) = current.started_at {
            let (started_dt, _) = parse_rfc3339_utc_epoch_ms(existing_started_at, "started_at")
                .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call started_at"))?;
            if occurred_dt < started_dt {
                return Err(ToolCallStoreError::Validation(vec![
                    RuntimeValidationError::new(
                        "occurred_at",
                        "non_monotonic_timestamp",
                        "occurred_at must not precede started_at",
                    ),
                ]));
            }
        }

        // Validate caller-supplied approval_id binding, immutability and status before persisting.
        if let Some(ref supplied_approval_id) = cmd.approval_id {
            if let Some(ref existing_approval_id) = current.approval_id {
                if existing_approval_id != supplied_approval_id.as_str() {
                    return Err(ToolCallStoreError::Conflict {
                        code: RuntimeConflictCode::BindingMismatch,
                        detail: "cannot overwrite an existing bound approval_id on tool call"
                            .to_owned(),
                    });
                }
            }
            let approval_row: Option<(String, String, String, String)> = sqlx::query_as(
                "SELECT tool_call_id, run_id, room_id, status
                 FROM approvals
                 WHERE approval_id = ?",
            )
            .bind(supplied_approval_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;
            let Some((apr_tc_id, apr_run_id, apr_room_id, apr_status)) = approval_row else {
                return Err(ToolCallStoreError::NotFound(format!(
                    "approval {supplied_approval_id} not found"
                )));
            };
            if apr_tc_id != current.tool_call_id
                || apr_run_id != current.run_id
                || apr_room_id != current.room_id
            {
                return Err(ToolCallStoreError::Conflict {
                    code: RuntimeConflictCode::BindingMismatch,
                    detail: "approval_id does not belong to this tool call, run and room"
                        .to_owned(),
                });
            }
            if matches!(
                cmd.next_status,
                ToolCallStatus::Authorized | ToolCallStatus::Running | ToolCallStatus::Completed
            ) && !matches!(apr_status.as_str(), "approved" | "consumed")
            {
                return Err(ToolCallStoreError::Conflict {
                    code: RuntimeConflictCode::ApprovalNotPending,
                    detail: format!(
                        "approval {supplied_approval_id} in status {apr_status} cannot authorize tool execution"
                    ),
                });
            }
        }

        let next_revision = cmd
            .expected_revision
            .checked_next()
            .map_err(|_| ToolCallStoreError::CorruptData("tool_call revision overflow"))?;
        let approval_id = cmd
            .approval_id
            .as_ref()
            .map(|id| id.as_str().to_owned())
            .or_else(|| current.approval_id.clone());
        let evidence_ids: Vec<String> =
            if cmd.next_status == ToolCallStatus::Denied || current.post_revocation_redacted {
                Vec::new()
            } else if cmd.evidence_ids.is_empty() {
                current.evidence_ids.clone()
            } else {
                cmd.evidence_ids
                    .iter()
                    .map(|id| id.as_str().to_owned())
                    .collect()
            };
        let evidence_ids_json = serde_json::to_string(&evidence_ids)
            .map_err(|_| ToolCallStoreError::CorruptData("serialize evidence_ids_json"))?;
        let lineage =
            if cmd.next_status == ToolCallStatus::Denied || current.post_revocation_redacted {
                None
            } else {
                cmd.calculation_lineage.or(current.calculation_lineage)
            };
        let calculation_lineage_json = lineage
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| ToolCallStoreError::CorruptData("serialize calculation_lineage_json"))?;
        let mut isolation = cmd.isolation.unwrap_or(current.isolation);
        if current.post_revocation_redacted {
            isolation.vault_ref = None;
        }
        let isolation_json = serde_json::to_string(&isolation)
            .map_err(|_| ToolCallStoreError::CorruptData("serialize isolation_json"))?;
        let cost = cmd.cost.unwrap_or(current.cost);
        let warnings = if current.post_revocation_redacted {
            Vec::new()
        } else {
            cmd.warnings.unwrap_or(current.warnings)
        };
        let warnings_json = serde_json::to_string(&warnings)
            .map_err(|_| ToolCallStoreError::CorruptData("serialize warnings_json"))?;
        let outcome_summary = if current.post_revocation_redacted {
            Some(WITHHELD_AFTER_REVOCATION_SUMMARY.to_owned())
        } else {
            cmd.outcome_summary.or(current.outcome_summary)
        };
        let started_at = if current.started_at.is_some() {
            current.started_at
        } else if matches!(cmd.next_status, ToolCallStatus::Running) {
            Some(cmd.occurred_at.clone())
        } else {
            None
        };
        let completed_at = if cmd.next_status.is_terminal() {
            Some(cmd.occurred_at.clone())
        } else {
            None
        };

        let updated = sqlx::query(
            "UPDATE tool_calls
             SET status = ?,
                 revision = ?,
                 outcome_summary = ?,
                 approval_id = ?,
                 evidence_ids_json = ?,
                 calculation_lineage_json = ?,
                 isolation_json = ?,
                 tokens_used = ?,
                 duration_ms = ?,
                 estimated_cost_micros = ?,
                 currency = ?,
                 quota_bucket = ?,
                 warnings_json = ?,
                 started_at = ?,
                 completed_at = ?
             WHERE tool_call_id = ? AND room_id = ? AND revision = ?",
        )
        .bind(cmd.next_status.as_str())
        .bind(next_revision.as_i64())
        .bind(outcome_summary.as_deref())
        .bind(approval_id.as_deref())
        .bind(&evidence_ids_json)
        .bind(calculation_lineage_json.as_deref())
        .bind(&isolation_json)
        .bind(cost.tokens_used as i64)
        .bind(cost.duration_ms as i64)
        .bind(cost.estimated_cost_micros as i64)
        .bind(&cost.currency)
        .bind(cost.quota_bucket.as_deref())
        .bind(&warnings_json)
        .bind(started_at.as_deref())
        .bind(completed_at.as_deref())
        .bind(cmd.tool_call_id.as_str())
        .bind(cmd.room_id.as_str())
        .bind(cmd.expected_revision.as_i64())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: "tool call changed concurrently during transition".to_owned(),
            });
        }

        let event_safe_input_summary = if current.post_revocation_redacted {
            REDACTED_INPUT_SUMMARY
        } else {
            current.safe_input_summary.as_str()
        };
        let event_outcome_summary = if current.post_revocation_redacted {
            Some(WITHHELD_AFTER_REVOCATION_SUMMARY)
        } else {
            outcome_summary.as_deref()
        };
        let payload = json!({
            "tool_call_id": &current.tool_call_id,
            "run_id": &current.run_id,
            "turn_id": &current.turn_id,
            "bot_id": &current.bot_id,
            "tool_id": &current.tool_id,
            "tool_version": &current.tool_version,
            "status": cmd.next_status.as_str(),
            "revision": next_revision.get(),
            "execution_generation": current.execution_generation,
            "execution_mode": current.execution_mode.as_str(),
            "approval_id": approval_id.as_deref(),
            "evidence_ids": &evidence_ids,
            "safe_input_summary": event_safe_input_summary,
            "outcome_summary": event_outcome_summary,
        });
        append_validated_runtime_event_tx(
            &mut tx,
            &cmd.room_id,
            "toolcall.status",
            cmd.tool_call_id.as_str(),
            next_revision,
            EventCauseKind::System,
            cmd.actor_principal_id.as_ref(),
            &cmd.occurred_at,
            &payload,
        )
        .await?;

        let audit_principal = PrincipalId::parse(initiating_principal_id)
            .map_err(|_| ToolCallStoreError::CorruptData("invalid initiating_principal_id"))?;
        let policy_revision = Revision::from_i64(run_policy_revision)
            .map_err(|_| ToolCallStoreError::CorruptData("invalid run policy_revision"))?;
        let (action_kind, policy_decision, outcome_code) = match cmd.next_status {
            ToolCallStatus::AwaitingApproval => (
                RuntimeAuditActionKind::ToolCallRequested,
                RuntimePolicyDecision::RequireApproval,
                "tool_call_awaiting_approval",
            ),
            ToolCallStatus::Authorized | ToolCallStatus::Running => (
                RuntimeAuditActionKind::ToolCallAuthorized,
                RuntimePolicyDecision::Allow,
                "tool_call_authorized",
            ),
            ToolCallStatus::Completed => (
                RuntimeAuditActionKind::ToolCallCompleted,
                RuntimePolicyDecision::Allow,
                "tool_call_completed",
            ),
            ToolCallStatus::Denied => (
                RuntimeAuditActionKind::ToolCallDenied,
                RuntimePolicyDecision::Deny,
                "tool_call_denied",
            ),
            ToolCallStatus::Failed
            | ToolCallStatus::Cancelled
            | ToolCallStatus::TimedOut
            | ToolCallStatus::Uncertain => (
                RuntimeAuditActionKind::ToolCallFailed,
                RuntimePolicyDecision::FailClosed,
                match cmd.next_status {
                    ToolCallStatus::Cancelled => "tool_call_cancelled",
                    ToolCallStatus::TimedOut => "tool_call_timed_out",
                    ToolCallStatus::Uncertain => "tool_call_uncertain",
                    _ => "tool_call_failed",
                },
            ),
            ToolCallStatus::Requested => {
                unreachable!("can_transition_to forbids Requested")
            }
        };
        let parsed_bot_id = BotId::parse(&current.bot_id)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call bot_id"))?;
        let parsed_bot_version = BotVersion::new(current.bot_version)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call bot_version"))?;
        let parsed_run_id = BotRunId::parse(&current.run_id)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call run_id"))?;
        let parsed_gen = ExecutionGeneration::new(current.execution_generation)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call generation"))?;
        let parsed_tool_id = ToolId::parse(&current.tool_id)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call tool_id"))?;
        let parsed_tool_version = ToolVersion::parse(&current.tool_version)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call tool_version"))?;
        let parsed_approval_id = approval_id
            .as_deref()
            .map(ApprovalId::parse)
            .transpose()
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call approval_id"))?;

        append_runtime_audit_record_tx(
            &mut tx,
            RecordRuntimeAuditCommand {
                audit_event_id: None,
                room_id: Some(cmd.room_id.clone()),
                principal_id: audit_principal,
                authorizer_principal_id: None,
                bot_id: Some(parsed_bot_id),
                bot_version: Some(parsed_bot_version),
                run_id: Some(parsed_run_id),
                execution_generation: Some(parsed_gen),
                tool_id: Some(parsed_tool_id),
                tool_version: Some(parsed_tool_version),
                tool_call_id: Some(cmd.tool_call_id.clone()),
                approval_id: parsed_approval_id,
                action_kind,
                policy_decision,
                policy_revision,
                outcome_code: outcome_code.to_owned(),
                outcome_summary: outcome_summary
                    .unwrap_or_else(|| format!("Tool call transitioned to {}.", cmd.next_status)),
                occurred_at: cmd.occurred_at.clone(),
            },
        )
        .await?;

        let mut receipt = load_tool_call_tx(&mut tx, &cmd.room_id, &cmd.tool_call_id).await?;
        if receipt.post_revocation_redacted {
            receipt.apply_post_revocation_projection();
        }
        tx.commit().await?;
        Ok(receipt)
    }

    /// Monotonically marks a tool call `post_revocation_redacted = 1` (valid on
    /// both active and terminal rows), emits a redacted `toolcall.status` event
    /// and appends a `policy_decision = redact` audit record.
    pub async fn mark_post_revocation_redacted(
        &self,
        cmd: MarkToolCallRedactedCommand,
    ) -> Result<ToolCallReceiptRecord, ToolCallStoreError> {
        let mut errors = Vec::new();
        let trimmed_reason = match validate_safe_public_text(&cmd.reason, "reason", 240) {
            Ok(trimmed) => trimmed,
            Err(err) => {
                errors.push(err);
                String::new()
            }
        };
        if let Err(err) = validate_utc_timestamp(&cmd.occurred_at, "occurred_at") {
            errors.push(err);
        }
        if !errors.is_empty() {
            return Err(ToolCallStoreError::Validation(errors));
        }
        let mut cmd = cmd;
        cmd.reason = trimmed_reason;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        match principal_kind_tx(&mut tx, &cmd.actor_principal_id)
            .await?
            .as_deref()
        {
            Some("human") => {}
            Some("bot") => {
                return Err(ToolCallStoreError::Forbidden(
                    "bot principals cannot authorize post-revocation redaction".to_owned(),
                ));
            }
            Some(_) => {
                return Err(ToolCallStoreError::CorruptData("unknown principal kind"));
            }
            None => {
                return Err(ToolCallStoreError::NotFound(format!(
                    "principal {} not found",
                    cmd.actor_principal_id
                )));
            }
        }

        let current = load_tool_call_tx(&mut tx, &cmd.room_id, &cmd.tool_call_id).await?;
        let is_room_owner: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ? AND owner_principal_id = ?)",
        )
        .bind(cmd.room_id.as_str())
        .bind(cmd.actor_principal_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        let is_active_member = is_active_room_member_tx(
            &mut tx,
            cmd.room_id.as_str(),
            cmd.actor_principal_id.as_str(),
        )
        .await?;
        let is_historical_principal = is_historical_tool_call_principal_tx(
            &mut tx,
            cmd.actor_principal_id.as_str(),
            &current.run_id,
            &current.tool_call_id,
        )
        .await?;
        if !is_room_owner && !is_active_member && !is_historical_principal {
            return Err(ToolCallStoreError::Forbidden(format!(
                "principal {} is not authorized to redact tool call {}",
                cmd.actor_principal_id, cmd.tool_call_id
            )));
        }
        if let Some(expected_rev) = cmd.expected_revision {
            if current.revision != expected_rev.get() {
                return Err(ToolCallStoreError::Conflict {
                    code: RuntimeConflictCode::StaleRevision,
                    detail: format!(
                        "expected tool call revision {}, actual {}",
                        expected_rev.get(),
                        current.revision
                    ),
                });
            }
        }

        let current_rev = Revision::new(current.revision)
            .map_err(|_| ToolCallStoreError::CorruptData("invalid tool_call revision"))?;
        let next_rev = current_rev
            .checked_next()
            .map_err(|_| ToolCallStoreError::CorruptData("tool_call revision overflow"))?;

        let updated = sqlx::query(
            "UPDATE tool_calls
             SET post_revocation_redacted = 1,
                 revision = ?
             WHERE tool_call_id = ? AND room_id = ? AND revision = ?",
        )
        .bind(next_rev.as_i64())
        .bind(cmd.tool_call_id.as_str())
        .bind(cmd.room_id.as_str())
        .bind(current_rev.as_i64())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(ToolCallStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: "tool call changed concurrently during post-revocation redaction"
                    .to_owned(),
            });
        }

        let payload = json!({
            "tool_call_id": &current.tool_call_id,
            "run_id": &current.run_id,
            "turn_id": &current.turn_id,
            "bot_id": &current.bot_id,
            "tool_id": &current.tool_id,
            "tool_version": &current.tool_version,
            "status": current.status.as_str(),
            "revision": next_rev.get(),
            "execution_generation": current.execution_generation,
            "execution_mode": current.execution_mode.as_str(),
            "approval_id": current.approval_id.as_deref(),
            "evidence_ids": Vec::<&str>::new(),
            "safe_input_summary": REDACTED_INPUT_SUMMARY,
            "outcome_summary": WITHHELD_AFTER_REVOCATION_SUMMARY,
        });
        append_validated_runtime_event_tx(
            &mut tx,
            &cmd.room_id,
            "toolcall.status",
            cmd.tool_call_id.as_str(),
            next_rev,
            EventCauseKind::Mutation,
            Some(&cmd.actor_principal_id),
            &cmd.occurred_at,
            &payload,
        )
        .await?;

        let run_policy_revision: i64 =
            sqlx::query_scalar("SELECT policy_revision FROM bot_runs WHERE run_id = ?")
                .bind(&current.run_id)
                .fetch_one(&mut *tx)
                .await?;
        let policy_revision = Revision::from_i64(run_policy_revision)
            .map_err(|_| ToolCallStoreError::CorruptData("invalid run policy_revision"))?;
        let parsed_bot_id = BotId::parse(&current.bot_id)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call bot_id"))?;
        let parsed_bot_version = BotVersion::new(current.bot_version)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call bot_version"))?;
        let parsed_run_id = BotRunId::parse(&current.run_id)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call run_id"))?;
        let parsed_gen = ExecutionGeneration::new(current.execution_generation)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call generation"))?;
        let parsed_tool_id = ToolId::parse(&current.tool_id)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call tool_id"))?;
        let parsed_tool_version = ToolVersion::parse(&current.tool_version)
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call tool_version"))?;
        let parsed_approval_id = current
            .approval_id
            .as_deref()
            .map(ApprovalId::parse)
            .transpose()
            .map_err(|_| ToolCallStoreError::CorruptData("corrupt tool_call approval_id"))?;

        append_runtime_audit_record_tx(
            &mut tx,
            RecordRuntimeAuditCommand {
                audit_event_id: None,
                room_id: Some(cmd.room_id.clone()),
                principal_id: cmd.actor_principal_id.clone(),
                authorizer_principal_id: Some(cmd.actor_principal_id.clone()),
                bot_id: Some(parsed_bot_id),
                bot_version: Some(parsed_bot_version),
                run_id: Some(parsed_run_id),
                execution_generation: Some(parsed_gen),
                tool_id: Some(parsed_tool_id),
                tool_version: Some(parsed_tool_version),
                tool_call_id: Some(cmd.tool_call_id.clone()),
                approval_id: parsed_approval_id,
                action_kind: RuntimeAuditActionKind::DisclosureChecked,
                policy_decision: RuntimePolicyDecision::Redact,
                policy_revision,
                outcome_code: "post_revocation_redacted".to_owned(),
                outcome_summary: cmd.reason,
                occurred_at: cmd.occurred_at,
            },
        )
        .await?;

        let mut receipt = load_tool_call_tx(&mut tx, &cmd.room_id, &cmd.tool_call_id).await?;
        receipt.apply_post_revocation_projection();
        tx.commit().await?;
        Ok(receipt)
    }

    /// Reads one sanitized tool-call receipt for an authorized human principal,
    /// withholding restricted details when `post_revocation_redacted` is set or
    /// when reading via historical attribution after room membership removal.
    pub async fn get_receipt_authorized(
        &self,
        viewer_principal_id: &PrincipalId,
        room_id: &RoomId,
        tool_call_id: &ResourceId,
    ) -> Result<ToolCallReceiptRecord, ToolCallStoreError> {
        let mut tx = self.pool.begin().await?;
        match principal_kind_tx(&mut tx, viewer_principal_id)
            .await?
            .as_deref()
        {
            Some("human") => {}
            Some("bot") => {
                return Err(ToolCallStoreError::Forbidden(
                    "bot principals cannot inspect room tool-call receipts".to_owned(),
                ));
            }
            Some(_) => return Err(ToolCallStoreError::CorruptData("unknown principal kind")),
            None => {
                return Err(ToolCallStoreError::NotFound(format!(
                    "principal {viewer_principal_id} not found"
                )));
            }
        }
        if !room_exists_tx(&mut tx, room_id).await? {
            return Err(ToolCallStoreError::NotFound(format!(
                "room {room_id} not found"
            )));
        }

        let mut receipt = load_tool_call_tx(&mut tx, room_id, tool_call_id).await?;
        let active_member =
            is_active_room_member_tx(&mut tx, room_id.as_str(), viewer_principal_id.as_str())
                .await?;
        let historical_principal = if active_member {
            false
        } else {
            is_historical_tool_call_principal_tx(
                &mut tx,
                viewer_principal_id.as_str(),
                &receipt.run_id,
                &receipt.tool_call_id,
            )
            .await?
        };
        tx.commit().await?;

        if !active_member && !historical_principal {
            return Err(ToolCallStoreError::Forbidden(format!(
                "principal {viewer_principal_id} is not authorized to inspect tool call {tool_call_id}"
            )));
        }
        if receipt.post_revocation_redacted || !active_member {
            receipt.apply_post_revocation_projection();
        }
        Ok(receipt)
    }

    /// Reads one sanitized tool-call receipt without room-membership filtering
    /// (for server-side reconciliation/broker use), still applying post-revocation
    /// redaction when `post_revocation_redacted == true`.
    pub async fn get_receipt(
        &self,
        room_id: &RoomId,
        tool_call_id: &ResourceId,
    ) -> Result<ToolCallReceiptRecord, ToolCallStoreError> {
        let mut tx = self.pool.begin().await?;
        let mut receipt = load_tool_call_tx(&mut tx, room_id, tool_call_id).await?;
        tx.commit().await?;
        if receipt.post_revocation_redacted {
            receipt.apply_post_revocation_projection();
        }
        Ok(receipt)
    }

    /// Lists sanitized tool-call receipts belonging to a run, ordered chronologically.
    pub async fn list_for_run(
        &self,
        room_id: &RoomId,
        run_id: &BotRunId,
    ) -> Result<Vec<ToolCallReceiptRecord>, ToolCallStoreError> {
        let sql = format!(
            "SELECT {TOOL_CALL_SELECT_COLUMNS}
             FROM tool_calls tc
             LEFT JOIN approvals a ON a.approval_id = tc.approval_id
             WHERE tc.room_id = ? AND tc.run_id = ?
             ORDER BY tc.requested_at ASC, tc.tool_call_id ASC"
        );
        let rows: Vec<ToolCallRow> = sqlx::query_as(&sql)
            .bind(room_id.as_str())
            .bind(run_id.as_str())
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let mut rec = decode_tool_call_row(row)?;
                if rec.post_revocation_redacted {
                    rec.apply_post_revocation_projection();
                }
                Ok(rec)
            })
            .collect()
    }

    /// Lists bounded sanitized tool-call receipts for a room, newest first.
    pub async fn list_for_room(
        &self,
        room_id: &RoomId,
        limit: usize,
    ) -> Result<Vec<ToolCallReceiptRecord>, ToolCallStoreError> {
        if limit == 0 || limit > 100 {
            return Err(ToolCallStoreError::Validation(vec![
                RuntimeValidationError::new(
                    "limit",
                    "out_of_range",
                    "limit must be between 1 and 100",
                ),
            ]));
        }
        let sql = format!(
            "SELECT {TOOL_CALL_SELECT_COLUMNS}
             FROM tool_calls tc
             LEFT JOIN approvals a ON a.approval_id = tc.approval_id
             WHERE tc.room_id = ?
             ORDER BY tc.requested_at DESC, tc.tool_call_id DESC
             LIMIT ?"
        );
        let rows: Vec<ToolCallRow> = sqlx::query_as(&sql)
            .bind(room_id.as_str())
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let mut rec = decode_tool_call_row(row)?;
                if rec.post_revocation_redacted {
                    rec.apply_post_revocation_projection();
                }
                Ok(rec)
            })
            .collect()
    }
}

async fn load_tool_call_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    tool_call_id: &ResourceId,
) -> Result<ToolCallReceiptRecord, ToolCallStoreError> {
    let sql = format!(
        "SELECT {TOOL_CALL_SELECT_COLUMNS}
         FROM tool_calls tc
         LEFT JOIN approvals a ON a.approval_id = tc.approval_id
         WHERE tc.room_id = ? AND tc.tool_call_id = ?"
    );
    let row: Option<ToolCallRow> = sqlx::query_as(&sql)
        .bind(room_id.as_str())
        .bind(tool_call_id.as_str())
        .fetch_optional(conn)
        .await?;
    match row {
        Some(row) => decode_tool_call_row(row),
        None => Err(ToolCallStoreError::NotFound(format!(
            "tool call {tool_call_id} not found in room {room_id}"
        ))),
    }
}

async fn is_historical_tool_call_principal_tx(
    conn: &mut SqliteConnection,
    viewer: &str,
    run_id: &str,
    tool_call_id: &str,
) -> Result<bool, sqlx::Error> {
    let initiated: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM bot_runs WHERE run_id = ? AND initiating_principal_id = ?)",
    )
    .bind(run_id)
    .bind(viewer)
    .fetch_one(&mut *conn)
    .await?;
    if initiated {
        return Ok(true);
    }
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM approvals
             WHERE tool_call_id = ?
               AND (owner_principal_id = ? OR acting_principal_id = ? OR authorizer_principal_id = ?)
         )",
    )
    .bind(tool_call_id)
    .bind(viewer)
    .bind(viewer)
    .bind(viewer)
    .fetch_one(&mut *conn)
    .await
}

fn decode_tool_call_row(row: ToolCallRow) -> Result<ToolCallReceiptRecord, ToolCallStoreError> {
    let status = ToolCallStatus::parse(&row.status)
        .ok_or(ToolCallStoreError::CorruptData("unknown tool_calls status"))?;
    let execution_mode = ExecutionMode::parse(&row.execution_mode).ok_or(
        ToolCallStoreError::CorruptData("unknown tool_calls execution_mode"),
    )?;
    let bot_version = u32::try_from(row.bot_version)
        .ok()
        .filter(|&v| v >= 1)
        .ok_or(ToolCallStoreError::CorruptData(
            "invalid tool_calls bot_version",
        ))?;
    let revision = u64::try_from(row.revision).ok().filter(|&v| v >= 1).ok_or(
        ToolCallStoreError::CorruptData("invalid tool_calls revision"),
    )?;
    let execution_generation = u64::try_from(row.execution_generation)
        .ok()
        .filter(|&v| v >= 1)
        .ok_or(ToolCallStoreError::CorruptData(
            "invalid tool_calls execution_generation",
        ))?;
    let evidence_ids: Vec<String> = serde_json::from_str(&row.evidence_ids_json)
        .map_err(|_| ToolCallStoreError::CorruptData("invalid tool_calls evidence_ids_json"))?;
    let calculation_lineage: Option<CalculationLineageRecord> = row
        .calculation_lineage_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| {
            ToolCallStoreError::CorruptData("invalid tool_calls calculation_lineage_json")
        })?;
    let isolation: WorkerIsolationReceiptRecord = serde_json::from_str(&row.isolation_json)
        .map_err(|_| ToolCallStoreError::CorruptData("invalid tool_calls isolation_json"))?;
    let warnings: Vec<String> = serde_json::from_str(&row.warnings_json)
        .map_err(|_| ToolCallStoreError::CorruptData("invalid tool_calls warnings_json"))?;
    let tokens_used = u64::try_from(row.tokens_used)
        .map_err(|_| ToolCallStoreError::CorruptData("negative tool_calls tokens_used"))?;
    let duration_ms = u64::try_from(row.duration_ms)
        .map_err(|_| ToolCallStoreError::CorruptData("negative tool_calls duration_ms"))?;
    let estimated_cost_micros = u64::try_from(row.estimated_cost_micros).map_err(|_| {
        ToolCallStoreError::CorruptData("negative tool_calls estimated_cost_micros")
    })?;
    let post_revocation_redacted = match row.post_revocation_redacted {
        0 => false,
        1 => true,
        _ => {
            return Err(ToolCallStoreError::CorruptData(
                "invalid tool_calls post_revocation_redacted flag",
            ));
        }
    };
    if let Some(ref status_str) = row.approval_status {
        if parse_approval_status(status_str).is_none() {
            return Err(ToolCallStoreError::CorruptData(
                "unknown joined approval status",
            ));
        }
    }

    Ok(ToolCallReceiptRecord {
        tool_call_id: row.tool_call_id,
        run_id: row.run_id,
        turn_id: row.turn_id,
        room_id: row.room_id,
        bot_id: row.bot_id,
        bot_version,
        tool_id: row.tool_id,
        tool_version: row.tool_version,
        status,
        revision,
        execution_generation,
        execution_mode,
        canonical_args_digest: row.canonical_args_digest,
        safe_input_summary: row.safe_input_summary,
        outcome_summary: row.outcome_summary,
        approval_id: row.approval_id,
        approval_status: row.approval_status,
        evidence_ids,
        calculation_lineage,
        isolation,
        cost: ToolCallCostSummaryRecord {
            tokens_used,
            duration_ms,
            estimated_cost_micros,
            currency: row.currency,
            quota_bucket: row.quota_bucket,
        },
        post_revocation_redacted,
        warnings,
        requested_at: row.requested_at,
        started_at: row.started_at,
        completed_at: row.completed_at,
    })
}

pub(crate) fn parse_approval_status(value: &str) -> Option<ApprovalStatus> {
    match value {
        "pending" => Some(ApprovalStatus::Pending),
        "approved" => Some(ApprovalStatus::Approved),
        "denied" => Some(ApprovalStatus::Denied),
        "cancelled" => Some(ApprovalStatus::Cancelled),
        "expired" => Some(ApprovalStatus::Expired),
        "consumed" => Some(ApprovalStatus::Consumed),
        _ => None,
    }
}
