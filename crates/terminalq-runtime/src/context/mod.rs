//! Centralized authorized `ContextAssembler`, untrusted-evidence fencing,
//! deterministic token/byte truncation receipts, injectable read-only memory
//! query seam, and anti-expansion delegation context packets (R004, R012).

pub mod fence;
pub mod truncation;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use terminalq_domain::approval::ApprovalBinding;
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotId, BotOutputType, BotVersion, DisclosureAuthorization,
    EffectiveBotPermissions, ProcessingDestination, ProcessingPolicyError, RoomBotGrants, ToolId,
};
use terminalq_domain::bot_run::{
    BotRun, BotRunError, BotRunId, BudgetDimension, ExecutionGeneration, TurnBudget, TurnId,
};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::membership::{
    HistoryBoundary, MembershipError, RoomAction, RoomMember, RoomMemberStatus,
};
use terminalq_domain::memory::{
    MemoryConfirmationStatus, MemoryItem, MemoryRecallContext, MemoryRecallRecord, MemoryScope,
    RoomMemoryCapturePolicy, authorize_memory_recall,
};
use terminalq_domain::policy::{
    AttributionError, BotActionAttribution, CallerIdentity, CallerResolutionInput,
    DestinationCheckRequest, ObjectVisibility, OperationKind, PolicyDenial, PolicyMode,
    PolicyOutcome, PolicyService, PrincipalRole, ProtectedObject, ProtectedSurface, ResolvedCaller,
    RoomPolicyContext, ServiceScope, contains_sensitive_marker,
};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_domain::room_policy::RoomStatus;
use terminalq_domain::turn_rules::HandoffId;

use crate::harness::{ExecutionRestrictions, HarnessExecutionRequest};
use crate::revocation_bus::{
    AccountRef, DisclosureAudienceScope, ReauthorizationDenied, RevocationBus, WorkAuthorization,
};
use crate::tools::evidence::{EvidenceEnvelope, EvidenceId, EvidenceVisibility};
use crate::tools::manifest::{ToolEffectClass, ToolManifest, ToolManifestRegistry};
use crate::tools::readonly::{
    TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE, TOOL_ID_PORTFOLIO_INSPECT,
};

pub use fence::{
    FenceError, FencedEvidenceBlock, FencedEvidenceInput, MAX_FENCE_ATTR_KEY_LEN,
    MAX_FENCE_ATTR_VALUE_LEN, MAX_FENCE_REF_ID_LEN, NON_EXECUTABLE_EVIDENCE_DIRECTIVE,
    SanitizedText, TRUSTED_POLICY_CLOSE_TAG, TRUSTED_POLICY_OPEN_TAG, UNTRUSTED_EVIDENCE_CLOSE_TAG,
    UNTRUSTED_EVIDENCE_OPEN_TAG, UntrustedEvidenceKind, escape_xml_attribute,
    fence_untrusted_evidence, fence_untrusted_evidence_with_byte_limit,
    render_trusted_policy_section, sanitize_and_escape_untrusted_text,
    truncate_escaped_body_safely, truncate_fenced_block_to_byte_limit, validate_fence_ref_id,
    verify_prompt_fencing,
};
pub use truncation::{
    BudgetCandidate, BudgetedPrompt, BudgetingConfig, ContextPriority, ContextTruncationReceipt,
    DEFAULT_MIN_PARTIAL_BODY_BYTES, IncludedRefRecord, OmissionReason, OmittedRefRecord,
    ReceiptMetadata, TruncationDecision, TruncationError, estimate_tokens,
    select_and_budget_evidence,
};

/// Maximum UTF-8 character length of a delegation handoff brief.
pub const MAX_HANDOFF_BRIEF_LEN: usize = 4_000;

/// Default maximum memory items requested from [`MemoryQueryProvider`] per assembly.
pub const DEFAULT_MAX_MEMORY_QUERY_ITEMS: usize = 64;

/// Mandatory safety, dissent, or conflict marker classification attached to an
/// authorized evidence item so truncation can never silently drop it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MandatoryMarkerKind {
    Safety,
    Dissent,
    Conflict,
}

impl MandatoryMarkerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Safety => "safety",
            Self::Dissent => "dissent",
            Self::Conflict => "conflict",
        }
    }

    pub const fn to_priority(self) -> ContextPriority {
        match self {
            Self::Safety => ContextPriority::MandatorySafety,
            Self::Dissent => ContextPriority::MandatoryDissent,
            Self::Conflict => ContextPriority::MandatoryConflict,
        }
    }
}

impl fmt::Display for MandatoryMarkerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// Injectable read-only memory query trait seam (D010 / Companion PRD 4)
// ---------------------------------------------------------------------------

/// Read-only query parameters passed to an injected [`MemoryQueryProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryQueryRequest {
    pub room_id: RoomId,
    pub initiating_user_id: PrincipalId,
    pub acting_bot_id: BotId,
    pub allowed_scopes: BTreeSet<MemoryScope>,
    pub policy_version: Revision,
    pub now_epoch_ms: u64,
    pub max_items: usize,
}

/// Errors returned by an injected [`MemoryQueryProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryQueryError {
    Unavailable { reason: String },
    InvalidQuery { reason: String },
}

impl fmt::Display for MemoryQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { reason } => {
                write!(f, "memory query provider unavailable: {reason}")
            }
            Self::InvalidQuery { reason } => write!(f, "invalid memory query: {reason}"),
        }
    }
}

impl std::error::Error for MemoryQueryError {}

/// Injectable strictly read-only memory retrieval seam (`&self` only, D010).
///
/// Providers may return candidate [`MemoryItem`]s; [`ContextAssembler`] always
/// re-authorizes every returned item fail-closed via
/// [`terminalq_domain::memory::authorize_memory_recall`] before fencing or
/// budgeting.
pub trait MemoryQueryProvider: Send + Sync {
    fn query_memories(
        &self,
        request: &MemoryQueryRequest,
    ) -> Result<Vec<MemoryItem>, MemoryQueryError>;
}

/// Read-only memory provider that always returns zero memories.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyMemoryQueryProvider;

impl MemoryQueryProvider for EmptyMemoryQueryProvider {
    fn query_memories(
        &self,
        _request: &MemoryQueryRequest,
    ) -> Result<Vec<MemoryItem>, MemoryQueryError> {
        Ok(Vec::new())
    }
}

/// Deterministic in-memory read-only memory provider for synthetic runs and tests.
///
/// Deliberately returns all stored items (optionally bounded by `max_items`) so
/// tests can prove that [`ContextAssembler`] enforces scope, ownership, bot
/// binding, lifecycle, expiry and revocation boundaries fail-closed even when a
/// provider over-fetches.
#[derive(Debug, Default, Clone)]
pub struct InMemoryMemoryQueryProvider {
    items: Vec<MemoryItem>,
}

impl InMemoryMemoryQueryProvider {
    pub fn new(items: impl IntoIterator<Item = MemoryItem>) -> Self {
        let mut items: Vec<MemoryItem> = items.into_iter().collect();
        items.sort_by(|a, b| a.memory_id().cmp(b.memory_id()));
        Self { items }
    }
}

impl MemoryQueryProvider for InMemoryMemoryQueryProvider {
    fn query_memories(
        &self,
        request: &MemoryQueryRequest,
    ) -> Result<Vec<MemoryItem>, MemoryQueryError> {
        Ok(self.items.iter().take(request.max_items).cloned().collect())
    }
}

// ---------------------------------------------------------------------------
// Candidate inputs presented to ContextAssembler
// ---------------------------------------------------------------------------

/// Candidate room message evaluated against history boundary, room scope and policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomMessageInput {
    pub message_id: String,
    pub room_id: RoomId,
    pub room_seq: u64,
    pub author_principal_id: PrincipalId,
    pub author_display_name: String,
    pub body: String,
    pub visibility: ObjectVisibility,
    pub is_triggering_message: bool,
    pub mandatory_marker: Option<MandatoryMarkerKind>,
    pub revoked: bool,
}

/// Candidate room artifact evaluated against history boundary, room scope and policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomArtifactInput {
    pub artifact_id: String,
    pub room_id: RoomId,
    pub room_seq: u64,
    pub artifact_kind: String,
    pub title: String,
    pub content: String,
    pub visibility: ObjectVisibility,
    pub mandatory_marker: Option<MandatoryMarkerKind>,
    pub revoked: bool,
}

/// Candidate tool evidence carrying an [`EvidenceEnvelope`] and authorization bindings.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolEvidenceInput {
    pub envelope: EvidenceEnvelope,
    pub owner_principal_id: PrincipalId,
    pub room_id: Option<RoomId>,
    pub allowed_bots: BTreeSet<BotId>,
    pub source_binding_id: Option<String>,
    pub source_account_ref: Option<AccountRef>,
    pub source_grant_id: Option<String>,
    pub required_scopes: BTreeSet<ServiceScope>,
    pub source_disclosure_id: Option<String>,
    pub expected_disclosure_content_sha256: Option<String>,
    pub expected_disclosure_audience_scope: Option<DisclosureAudienceScope>,
    pub policy_version: Option<u64>,
    pub mandatory_marker: Option<MandatoryMarkerKind>,
    pub recency_seq: u64,
}

/// Candidate supplemental evidence (documents, web content, or external notes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupplementalEvidenceInput {
    pub ref_id: String,
    pub kind: UntrustedEvidenceKind,
    pub source_locator: String,
    pub content: String,
    pub visibility: ObjectVisibility,
    pub mandatory_marker: Option<MandatoryMarkerKind>,
    pub revoked: bool,
    pub recency_seq: u64,
}

// ---------------------------------------------------------------------------
// Effective tool definition & delegation context
// ---------------------------------------------------------------------------

/// Effective operator-approved, room-permitted tool definition exposed in
/// `<trusted_policy>` for a bot run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveToolDefinition {
    pub tool_id: String,
    pub version: String,
    pub display_name: String,
    pub description: String,
    pub effect_class: ToolEffectClass,
    pub approval_required: bool,
    pub required_scopes: Vec<String>,
    pub input_schema_digest: String,
    pub input_schema_summary: String,
    pub output_schema_summary: String,
}

impl EffectiveToolDefinition {
    fn from_manifest(manifest: &ToolManifest) -> Self {
        Self {
            tool_id: manifest.tool_id().as_str().to_owned(),
            version: manifest.version().as_str().to_owned(),
            display_name: manifest.display_name().to_owned(),
            description: manifest.description().to_owned(),
            effect_class: manifest.effect_class(),
            approval_required: manifest.approval_required(),
            required_scopes: manifest
                .required_scopes()
                .iter()
                .map(|s| s.as_str().to_owned())
                .collect(),
            input_schema_digest: manifest.input_schema_digest().as_str().to_owned(),
            input_schema_summary: manifest.input_schema_summary().to_owned(),
            output_schema_summary: manifest.output_schema_summary().to_owned(),
        }
    }
}

/// Effective intersected history sequence window `[visible_from_seq, visible_through_seq]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveHistoryWindow {
    visible_from_seq: u64,
    visible_through_seq: Option<u64>,
    empty: bool,
}

impl EffectiveHistoryWindow {
    pub const fn from_boundary(boundary: &HistoryBoundary) -> Self {
        Self {
            visible_from_seq: boundary.visible_from_seq(),
            visible_through_seq: boundary.visible_through_seq(),
            empty: false,
        }
    }

    /// Computes the strict intersection of two history windows.
    pub fn intersect(self, other: Self) -> Self {
        if self.empty || other.empty {
            return Self {
                visible_from_seq: self.visible_from_seq.max(other.visible_from_seq),
                visible_through_seq: Some(0),
                empty: true,
            };
        }
        let from = self.visible_from_seq.max(other.visible_from_seq);
        let through = match (self.visible_through_seq, other.visible_through_seq) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let empty = through.is_some_and(|t| t < from);
        Self {
            visible_from_seq: from,
            visible_through_seq: through,
            empty,
        }
    }

    /// Clamps the upper bound of this window to `input_cutoff_seq`.
    pub fn cap_at_cutoff(self, input_cutoff_seq: u64) -> Self {
        self.intersect(Self {
            visible_from_seq: 0,
            visible_through_seq: Some(input_cutoff_seq),
            empty: false,
        })
    }

    pub const fn permits_seq(self, room_seq: u64) -> bool {
        if self.empty || room_seq < self.visible_from_seq {
            return false;
        }
        match self.visible_through_seq {
            Some(through) => room_seq <= through,
            None => true,
        }
    }

    pub const fn is_empty(self) -> bool {
        self.empty
    }

    pub const fn visible_from_seq(self) -> u64 {
        self.visible_from_seq
    }

    pub const fn visible_through_seq(self) -> Option<u64> {
        self.visible_through_seq
    }
}

/// Errors returned when constructing or validating a bounded [`DelegationContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelegationError {
    ParentLacksDelegateCapability {
        bot_id: BotId,
    },
    SelfOrCycleHandoff {
        delegating_bot_id: BotId,
        recipient_bot_id: BotId,
    },
    DuplicateRunId {
        run_id: BotRunId,
    },
    HandoffDepthExceeded {
        depth: u32,
        max_hops: u32,
    },
    InputCutoffExpansion {
        requested: u64,
        parent_cutoff: u64,
    },
    HistoryBoundaryExpansion {
        reason: String,
    },
    CapabilityExpansion {
        capability: BotCapability,
    },
    ToolExpansion {
        tool_id: ToolId,
    },
    MemoryScopeExpansion {
        scope: MemoryScope,
    },
    PrivateEvidenceExpansion {
        evidence_id: EvidenceId,
    },
    BudgetViolation(BotRunError),
    InvalidHandoffBrief {
        reason: String,
    },
    BindingMismatch {
        field: &'static str,
    },
    RoomMismatch {
        expected: RoomId,
        actual: RoomId,
    },
    PolicyRevisionMismatch {
        expected: Revision,
        actual: Revision,
    },
}

impl From<BotRunError> for DelegationError {
    fn from(value: BotRunError) -> Self {
        Self::BudgetViolation(value)
    }
}

impl fmt::Display for DelegationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParentLacksDelegateCapability { bot_id } => {
                write!(
                    f,
                    "delegating bot {bot_id} lacks delegate_handoff capability"
                )
            }
            Self::SelfOrCycleHandoff {
                delegating_bot_id,
                recipient_bot_id,
            } => write!(
                f,
                "delegation from {delegating_bot_id} to {recipient_bot_id} rejected: self or cyclic handoff"
            ),
            Self::DuplicateRunId { run_id } => {
                write!(
                    f,
                    "delegation child_run_id {run_id} must differ from parent_run_id"
                )
            }
            Self::HandoffDepthExceeded { depth, max_hops } => {
                write!(f, "delegation hop depth {depth} exceeds limit {max_hops}")
            }
            Self::InputCutoffExpansion {
                requested,
                parent_cutoff,
            } => write!(
                f,
                "delegation cannot expand input_cutoff_seq ({requested}) beyond parent ({parent_cutoff})"
            ),
            Self::HistoryBoundaryExpansion { reason } => {
                write!(f, "delegation cannot expand history boundary: {reason}")
            }
            Self::CapabilityExpansion { capability } => write!(
                f,
                "delegation cannot grant capability '{capability}' outside parent ∩ recipient permissions"
            ),
            Self::ToolExpansion { tool_id } => write!(
                f,
                "delegation cannot grant tool '{tool_id}' outside parent ∩ recipient permissions"
            ),
            Self::MemoryScopeExpansion { scope } => write!(
                f,
                "delegation cannot expand memory scope '{scope}' beyond initiating delegation"
            ),
            Self::PrivateEvidenceExpansion { evidence_id } => write!(
                f,
                "delegation cannot expose private owner evidence '{evidence_id}' without explicit authorization"
            ),
            Self::BudgetViolation(err) => err.fmt(f),
            Self::InvalidHandoffBrief { reason } => {
                write!(f, "invalid handoff brief: {reason}")
            }
            Self::BindingMismatch { field } => {
                write!(f, "delegation context mismatch on field '{field}'")
            }
            Self::RoomMismatch { expected, actual } => {
                write!(
                    f,
                    "delegation room mismatch: expected {expected}, got {actual}"
                )
            }
            Self::PolicyRevisionMismatch { expected, actual } => write!(
                f,
                "delegation policy revision mismatch: expected {expected}, got {actual}"
            ),
        }
    }
}

impl std::error::Error for DelegationError {}

/// Input specification for deriving a bounded root handoff [`DelegationContext`].
#[derive(Debug, Clone)]
pub struct DelegationSpec<'a> {
    pub handoff_id: HandoffId,
    pub turn_id: TurnId,
    pub room_id: RoomId,
    pub initiating_user_id: PrincipalId,
    pub parent_run_id: BotRunId,
    pub child_run_id: BotRunId,
    pub parent_permissions: &'a EffectiveBotPermissions,
    pub recipient_permissions: &'a EffectiveBotPermissions,
    pub parent_history_boundary: &'a HistoryBoundary,
    pub recipient_history_boundary: &'a HistoryBoundary,
    pub requested_history_boundary: Option<&'a HistoryBoundary>,
    pub parent_input_cutoff_seq: u64,
    pub requested_input_cutoff_seq: u64,
    pub max_handoff_hops: u32,
    pub parent_allowed_memory_scopes: BTreeSet<MemoryScope>,
    pub requested_memory_scopes: BTreeSet<MemoryScope>,
    pub requested_capabilities: BTreeSet<BotCapability>,
    pub requested_tools: BTreeSet<ToolId>,
    pub parent_delegable_private_evidence_ids: BTreeSet<EvidenceId>,
    pub requested_private_evidence_ids: BTreeSet<EvidenceId>,
    pub parent_budget: TurnBudget,
    pub requested_budget: TurnBudget,
    pub handoff_brief: String,
}

/// Input specification for deriving a nested (hop 2+) [`DelegationContext`]
/// from an active parent [`DelegationContext`] without expanding scope or budget.
#[derive(Debug, Clone)]
pub struct ChildDelegationSpec<'a> {
    pub handoff_id: HandoffId,
    pub child_run_id: BotRunId,
    pub current_bot_permissions: &'a EffectiveBotPermissions,
    pub recipient_permissions: &'a EffectiveBotPermissions,
    pub recipient_history_boundary: &'a HistoryBoundary,
    pub requested_history_boundary: Option<&'a HistoryBoundary>,
    pub requested_input_cutoff_seq: u64,
    pub requested_memory_scopes: BTreeSet<MemoryScope>,
    pub requested_capabilities: BTreeSet<BotCapability>,
    pub requested_tools: BTreeSet<ToolId>,
    pub requested_private_evidence_ids: BTreeSet<EvidenceId>,
    pub requested_budget: TurnBudget,
    pub handoff_brief: String,
}

/// Immutable, anti-expansion delegation packet binding the recipient bot's
/// authorized context, scopes, tools, history boundary, and remaining budgets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationContext {
    handoff_id: HandoffId,
    turn_id: TurnId,
    room_id: RoomId,
    initiating_user_id: PrincipalId,
    parent_run_id: BotRunId,
    child_run_id: BotRunId,
    delegating_bot_id: BotId,
    recipient_bot_id: BotId,
    ancestor_bots: BTreeSet<BotId>,
    hop_depth: u32,
    max_handoff_hops: u32,
    policy_revision: Revision,
    input_cutoff_seq: u64,
    effective_history_window: EffectiveHistoryWindow,
    allowed_capabilities: BTreeSet<BotCapability>,
    allowed_tools: BTreeSet<ToolId>,
    allowed_memory_scopes: BTreeSet<MemoryScope>,
    allowed_private_evidence_ids: BTreeSet<EvidenceId>,
    budget: TurnBudget,
    handoff_brief: String,
}

impl DelegationContext {
    /// Derives a bounded hop-1 [`DelegationContext`] from a parent bot's
    /// effective authority and remaining [`TurnBudget`], returning
    /// `(updated_parent_budget, delegation_context)`.
    ///
    /// Fails closed on any attempt to expand hop depth, cycles, watermark,
    /// history boundary, capabilities, tools, memory scopes, private evidence,
    /// or remaining turn budgets.
    pub fn derive_from_parent(
        spec: DelegationSpec<'_>,
    ) -> Result<(TurnBudget, Self), DelegationError> {
        if spec.parent_permissions.room_id() != &spec.room_id {
            return Err(DelegationError::RoomMismatch {
                expected: spec.room_id,
                actual: spec.parent_permissions.room_id().clone(),
            });
        }
        if spec.recipient_permissions.room_id() != &spec.room_id {
            return Err(DelegationError::RoomMismatch {
                expected: spec.room_id,
                actual: spec.recipient_permissions.room_id().clone(),
            });
        }
        if spec.parent_permissions.policy_revision() != spec.recipient_permissions.policy_revision()
        {
            return Err(DelegationError::PolicyRevisionMismatch {
                expected: spec.parent_permissions.policy_revision(),
                actual: spec.recipient_permissions.policy_revision(),
            });
        }

        let delegating_bot_id = spec.parent_permissions.bot_id().clone();
        let recipient_bot_id = spec.recipient_permissions.bot_id().clone();
        let ancestor_bots = BTreeSet::from([delegating_bot_id.clone()]);

        Self::derive_checked(CheckedDelegationArgs {
            handoff_id: spec.handoff_id,
            turn_id: spec.turn_id,
            room_id: spec.room_id,
            initiating_user_id: spec.initiating_user_id,
            parent_run_id: spec.parent_run_id,
            child_run_id: spec.child_run_id,
            delegating_bot_id,
            recipient_bot_id,
            ancestor_bots,
            parent_hop_depth: 0,
            max_handoff_hops: spec.max_handoff_hops,
            policy_revision: spec.parent_permissions.policy_revision(),
            parent_capabilities: spec.parent_permissions.effective_capabilities(),
            recipient_capabilities: spec.recipient_permissions.effective_capabilities(),
            requested_capabilities: &spec.requested_capabilities,
            parent_tools: spec.parent_permissions.effective_tools(),
            recipient_tools: spec.recipient_permissions.effective_tools(),
            requested_tools: &spec.requested_tools,
            parent_history_window: EffectiveHistoryWindow::from_boundary(
                spec.parent_history_boundary,
            ),
            recipient_history_window: EffectiveHistoryWindow::from_boundary(
                spec.recipient_history_boundary,
            ),
            requested_history_boundary: spec.requested_history_boundary,
            parent_input_cutoff_seq: spec.parent_input_cutoff_seq,
            requested_input_cutoff_seq: spec.requested_input_cutoff_seq,
            parent_allowed_memory_scopes: &spec.parent_allowed_memory_scopes,
            requested_memory_scopes: &spec.requested_memory_scopes,
            parent_delegable_private_evidence_ids: &spec.parent_delegable_private_evidence_ids,
            requested_private_evidence_ids: &spec.requested_private_evidence_ids,
            parent_budget: spec.parent_budget,
            requested_budget: spec.requested_budget,
            handoff_brief: spec.handoff_brief,
        })
    }

    /// Derives a bounded hop-1 [`DelegationContext`] directly alongside
    /// [`BotRun::spawn_handoff`] so both the child [`BotRun`] and its
    /// [`DelegationContext`] deduct atomically from the parent run's budget.
    pub fn derive_for_bot_run(
        parent_run: &mut BotRun,
        recipient_bot_version: BotVersion,
        spec: DelegationSpec<'_>,
    ) -> Result<(BotRun, Self), DelegationError> {
        if parent_run.run_id() != &spec.parent_run_id {
            return Err(DelegationError::BindingMismatch {
                field: "parent_run_id",
            });
        }
        if parent_run.turn_id() != &spec.turn_id {
            return Err(DelegationError::BindingMismatch { field: "turn_id" });
        }
        if parent_run.room_id() != &spec.room_id {
            return Err(DelegationError::RoomMismatch {
                expected: parent_run.room_id().clone(),
                actual: spec.room_id,
            });
        }
        if parent_run.bot_id() != spec.parent_permissions.bot_id() {
            return Err(DelegationError::BindingMismatch {
                field: "parent_bot_id",
            });
        }
        if parent_run.policy_revision() != spec.parent_permissions.policy_revision() {
            return Err(DelegationError::PolicyRevisionMismatch {
                expected: parent_run.policy_revision(),
                actual: spec.parent_permissions.policy_revision(),
            });
        }
        if parent_run.budget() != spec.parent_budget {
            return Err(DelegationError::BindingMismatch {
                field: "parent_budget",
            });
        }

        let child_run_id = spec.child_run_id.clone();
        let recipient_bot_id = spec.recipient_permissions.bot_id().clone();
        let requested_budget = spec.requested_budget;

        // Validate delegation invariants first so parent_run stays untouched on error.
        let (_updated_parent_budget, delegation) = Self::derive_from_parent(spec)?;
        let child_run = parent_run.spawn_handoff(
            child_run_id,
            recipient_bot_id,
            recipient_bot_version,
            requested_budget,
        )?;
        Ok((child_run, delegation))
    }

    /// Derives a nested (multi-hop) child [`DelegationContext`] from `self`,
    /// returning `(updated_current_budget, child_delegation)`.
    ///
    /// Guarantees transitive non-expansion across hops: a recipient bot cannot
    /// recover capabilities, tools, history, memory scopes, private evidence,
    /// hop depth, or budget that were narrowed out at an earlier hop.
    pub fn derive_child(
        &self,
        current_remaining_budget: TurnBudget,
        spec: ChildDelegationSpec<'_>,
    ) -> Result<(TurnBudget, Self), DelegationError> {
        if spec.current_bot_permissions.bot_id() != &self.recipient_bot_id {
            return Err(DelegationError::BindingMismatch {
                field: "current_bot_permissions",
            });
        }
        if spec.recipient_permissions.room_id() != &self.room_id {
            return Err(DelegationError::RoomMismatch {
                expected: self.room_id.clone(),
                actual: spec.recipient_permissions.room_id().clone(),
            });
        }
        if spec.recipient_permissions.policy_revision() != self.policy_revision {
            return Err(DelegationError::PolicyRevisionMismatch {
                expected: self.policy_revision,
                actual: spec.recipient_permissions.policy_revision(),
            });
        }
        // Current remaining budget must never exceed the budget granted to this delegation.
        verify_budget_within(current_remaining_budget, self.budget)?;

        let effective_parent_caps: BTreeSet<BotCapability> = self
            .allowed_capabilities
            .intersection(spec.current_bot_permissions.effective_capabilities())
            .copied()
            .collect();
        let effective_parent_tools: BTreeSet<ToolId> = self
            .allowed_tools
            .intersection(spec.current_bot_permissions.effective_tools())
            .cloned()
            .collect();

        let mut next_ancestors = self.ancestor_bots.clone();
        next_ancestors.insert(self.recipient_bot_id.clone());

        Self::derive_checked(CheckedDelegationArgs {
            handoff_id: spec.handoff_id,
            turn_id: self.turn_id.clone(),
            room_id: self.room_id.clone(),
            initiating_user_id: self.initiating_user_id.clone(),
            parent_run_id: self.child_run_id.clone(),
            child_run_id: spec.child_run_id,
            delegating_bot_id: self.recipient_bot_id.clone(),
            recipient_bot_id: spec.recipient_permissions.bot_id().clone(),
            ancestor_bots: next_ancestors,
            parent_hop_depth: self.hop_depth,
            max_handoff_hops: self.max_handoff_hops,
            policy_revision: self.policy_revision,
            parent_capabilities: &effective_parent_caps,
            recipient_capabilities: spec.recipient_permissions.effective_capabilities(),
            requested_capabilities: &spec.requested_capabilities,
            parent_tools: &effective_parent_tools,
            recipient_tools: spec.recipient_permissions.effective_tools(),
            requested_tools: &spec.requested_tools,
            parent_history_window: self.effective_history_window,
            recipient_history_window: EffectiveHistoryWindow::from_boundary(
                spec.recipient_history_boundary,
            ),
            requested_history_boundary: spec.requested_history_boundary,
            parent_input_cutoff_seq: self.input_cutoff_seq,
            requested_input_cutoff_seq: spec.requested_input_cutoff_seq,
            parent_allowed_memory_scopes: &self.allowed_memory_scopes,
            requested_memory_scopes: &spec.requested_memory_scopes,
            parent_delegable_private_evidence_ids: &self.allowed_private_evidence_ids,
            requested_private_evidence_ids: &spec.requested_private_evidence_ids,
            parent_budget: current_remaining_budget,
            requested_budget: spec.requested_budget,
            handoff_brief: spec.handoff_brief,
        })
    }

    fn derive_checked(
        args: CheckedDelegationArgs<'_>,
    ) -> Result<(TurnBudget, Self), DelegationError> {
        if !args
            .parent_capabilities
            .contains(&BotCapability::DelegateHandoff)
        {
            return Err(DelegationError::ParentLacksDelegateCapability {
                bot_id: args.delegating_bot_id,
            });
        }
        if args.delegating_bot_id == args.recipient_bot_id
            || args.ancestor_bots.contains(&args.recipient_bot_id)
        {
            return Err(DelegationError::SelfOrCycleHandoff {
                delegating_bot_id: args.delegating_bot_id,
                recipient_bot_id: args.recipient_bot_id,
            });
        }
        if args.child_run_id == args.parent_run_id {
            return Err(DelegationError::DuplicateRunId {
                run_id: args.child_run_id,
            });
        }

        let next_hop_depth = args.parent_hop_depth.saturating_add(1);
        if next_hop_depth > args.max_handoff_hops {
            return Err(DelegationError::HandoffDepthExceeded {
                depth: next_hop_depth,
                max_hops: args.max_handoff_hops,
            });
        }

        if args.requested_input_cutoff_seq > args.parent_input_cutoff_seq {
            return Err(DelegationError::InputCutoffExpansion {
                requested: args.requested_input_cutoff_seq,
                parent_cutoff: args.parent_input_cutoff_seq,
            });
        }

        let mut effective_history_window = args
            .parent_history_window
            .intersect(args.recipient_history_window);

        if let Some(requested_boundary) = args.requested_history_boundary {
            if requested_boundary.visible_from_seq() < args.parent_history_window.visible_from_seq()
            {
                return Err(DelegationError::HistoryBoundaryExpansion {
                    reason: format!(
                        "requested visible_from_seq ({}) precedes parent visible_from_seq ({})",
                        requested_boundary.visible_from_seq(),
                        args.parent_history_window.visible_from_seq()
                    ),
                });
            }
            if let Some(parent_through) = args.parent_history_window.visible_through_seq() {
                match requested_boundary.visible_through_seq() {
                    None => {
                        return Err(DelegationError::HistoryBoundaryExpansion {
                            reason: format!(
                                "requested unbounded history exceeds parent visible_through_seq ({parent_through})"
                            ),
                        });
                    }
                    Some(req_through) if req_through > parent_through => {
                        return Err(DelegationError::HistoryBoundaryExpansion {
                            reason: format!(
                                "requested visible_through_seq ({req_through}) exceeds parent visible_through_seq ({parent_through})"
                            ),
                        });
                    }
                    _ => {}
                }
            }
            effective_history_window = effective_history_window
                .intersect(EffectiveHistoryWindow::from_boundary(requested_boundary));
        }

        for cap in args.requested_capabilities {
            if !args.parent_capabilities.contains(cap) || !args.recipient_capabilities.contains(cap)
            {
                return Err(DelegationError::CapabilityExpansion { capability: *cap });
            }
        }
        for tool in args.requested_tools {
            if !args.parent_tools.contains(tool) || !args.recipient_tools.contains(tool) {
                return Err(DelegationError::ToolExpansion {
                    tool_id: tool.clone(),
                });
            }
        }
        for scope in args.requested_memory_scopes {
            if *scope == MemoryScope::UserPrivate
                || !args.parent_allowed_memory_scopes.contains(scope)
            {
                return Err(DelegationError::MemoryScopeExpansion { scope: *scope });
            }
        }
        for ev_id in args.requested_private_evidence_ids {
            if !args.parent_delegable_private_evidence_ids.contains(ev_id) {
                return Err(DelegationError::PrivateEvidenceExpansion {
                    evidence_id: ev_id.clone(),
                });
            }
        }

        let brief_trimmed = args.handoff_brief.trim();
        if brief_trimmed.is_empty() {
            return Err(DelegationError::InvalidHandoffBrief {
                reason: "handoff brief must not be blank".to_owned(),
            });
        }
        if brief_trimmed.chars().count() > MAX_HANDOFF_BRIEF_LEN {
            return Err(DelegationError::InvalidHandoffBrief {
                reason: format!("handoff brief exceeds {MAX_HANDOFF_BRIEF_LEN} characters"),
            });
        }

        let (updated_parent_budget, child_budget) = args
            .parent_budget
            .derive_handoff_budget(args.requested_budget)?;

        Ok((
            updated_parent_budget,
            Self {
                handoff_id: args.handoff_id,
                turn_id: args.turn_id,
                room_id: args.room_id,
                initiating_user_id: args.initiating_user_id,
                parent_run_id: args.parent_run_id,
                child_run_id: args.child_run_id,
                delegating_bot_id: args.delegating_bot_id,
                recipient_bot_id: args.recipient_bot_id,
                ancestor_bots: args.ancestor_bots,
                hop_depth: next_hop_depth,
                max_handoff_hops: args.max_handoff_hops,
                policy_revision: args.policy_revision,
                input_cutoff_seq: args.requested_input_cutoff_seq,
                effective_history_window,
                allowed_capabilities: args.requested_capabilities.clone(),
                allowed_tools: args.requested_tools.clone(),
                allowed_memory_scopes: args.requested_memory_scopes.clone(),
                allowed_private_evidence_ids: args.requested_private_evidence_ids.clone(),
                budget: child_budget,
                handoff_brief: brief_trimmed.to_owned(),
            },
        ))
    }

    pub fn handoff_id(&self) -> &HandoffId {
        &self.handoff_id
    }

    pub fn turn_id(&self) -> &TurnId {
        &self.turn_id
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub fn initiating_user_id(&self) -> &PrincipalId {
        &self.initiating_user_id
    }

    pub fn parent_run_id(&self) -> &BotRunId {
        &self.parent_run_id
    }

    pub fn child_run_id(&self) -> &BotRunId {
        &self.child_run_id
    }

    pub fn delegating_bot_id(&self) -> &BotId {
        &self.delegating_bot_id
    }

    pub fn recipient_bot_id(&self) -> &BotId {
        &self.recipient_bot_id
    }

    pub const fn hop_depth(&self) -> u32 {
        self.hop_depth
    }

    pub const fn max_handoff_hops(&self) -> u32 {
        self.max_handoff_hops
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }

    pub const fn input_cutoff_seq(&self) -> u64 {
        self.input_cutoff_seq
    }

    pub const fn effective_history_window(&self) -> EffectiveHistoryWindow {
        self.effective_history_window
    }

    pub fn allowed_capabilities(&self) -> &BTreeSet<BotCapability> {
        &self.allowed_capabilities
    }

    pub fn allowed_tools(&self) -> &BTreeSet<ToolId> {
        &self.allowed_tools
    }

    pub fn allowed_memory_scopes(&self) -> &BTreeSet<MemoryScope> {
        &self.allowed_memory_scopes
    }

    pub fn permits_private_evidence(&self, evidence_id: &EvidenceId) -> bool {
        self.allowed_private_evidence_ids.contains(evidence_id)
    }

    pub const fn budget(&self) -> TurnBudget {
        self.budget
    }

    pub fn handoff_brief(&self) -> &str {
        &self.handoff_brief
    }
}

struct CheckedDelegationArgs<'a> {
    handoff_id: HandoffId,
    turn_id: TurnId,
    room_id: RoomId,
    initiating_user_id: PrincipalId,
    parent_run_id: BotRunId,
    child_run_id: BotRunId,
    delegating_bot_id: BotId,
    recipient_bot_id: BotId,
    ancestor_bots: BTreeSet<BotId>,
    parent_hop_depth: u32,
    max_handoff_hops: u32,
    policy_revision: Revision,
    parent_capabilities: &'a BTreeSet<BotCapability>,
    recipient_capabilities: &'a BTreeSet<BotCapability>,
    requested_capabilities: &'a BTreeSet<BotCapability>,
    parent_tools: &'a BTreeSet<ToolId>,
    recipient_tools: &'a BTreeSet<ToolId>,
    requested_tools: &'a BTreeSet<ToolId>,
    parent_history_window: EffectiveHistoryWindow,
    recipient_history_window: EffectiveHistoryWindow,
    requested_history_boundary: Option<&'a HistoryBoundary>,
    parent_input_cutoff_seq: u64,
    requested_input_cutoff_seq: u64,
    parent_allowed_memory_scopes: &'a BTreeSet<MemoryScope>,
    requested_memory_scopes: &'a BTreeSet<MemoryScope>,
    parent_delegable_private_evidence_ids: &'a BTreeSet<EvidenceId>,
    requested_private_evidence_ids: &'a BTreeSet<EvidenceId>,
    parent_budget: TurnBudget,
    requested_budget: TurnBudget,
    handoff_brief: String,
}

fn verify_budget_within(actual: TurnBudget, limit: TurnBudget) -> Result<(), DelegationError> {
    if actual.remaining_time_ms() > limit.remaining_time_ms() {
        return Err(DelegationError::BudgetViolation(
            BotRunError::HandoffBudgetExpansion {
                dimension: BudgetDimension::TimeMs,
                requested: actual.remaining_time_ms(),
                parent_remaining: limit.remaining_time_ms(),
            },
        ));
    }
    if actual.remaining_tokens() > limit.remaining_tokens() {
        return Err(DelegationError::BudgetViolation(
            BotRunError::HandoffBudgetExpansion {
                dimension: BudgetDimension::Tokens,
                requested: actual.remaining_tokens(),
                parent_remaining: limit.remaining_tokens(),
            },
        ));
    }
    if actual.remaining_tool_calls() > limit.remaining_tool_calls() {
        return Err(DelegationError::BudgetViolation(
            BotRunError::HandoffBudgetExpansion {
                dimension: BudgetDimension::ToolCalls,
                requested: u64::from(actual.remaining_tool_calls()),
                parent_remaining: u64::from(limit.remaining_tool_calls()),
            },
        ));
    }
    if actual.remaining_handoffs() > limit.remaining_handoffs() {
        return Err(DelegationError::BudgetViolation(
            BotRunError::HandoffBudgetExpansion {
                dimension: BudgetDimension::Handoffs,
                requested: u64::from(actual.remaining_handoffs()),
                parent_remaining: u64::from(limit.remaining_handoffs()),
            },
        ));
    }
    Ok(())
}

/// Safe provenance summary attached to [`AssembledContext`] for delegated runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationProvenance {
    pub handoff_id: String,
    pub parent_run_id: String,
    pub delegating_bot_id: String,
    pub recipient_bot_id: String,
    pub hop_depth: u32,
    pub max_handoff_hops: u32,
}

// ---------------------------------------------------------------------------
// ContextAssemblyRequest, AssembledContext, ContextAssembler
// ---------------------------------------------------------------------------

/// Complete authorized assembly input for one [`BotRun`].
#[derive(Debug, Clone)]
pub struct ContextAssemblyRequest<'a> {
    pub run_id: BotRunId,
    pub turn_id: TurnId,
    pub execution_generation: ExecutionGeneration,
    pub room_id: RoomId,
    pub room_status: RoomStatus,
    pub input_cutoff_seq: u64,
    pub policy_revision: Revision,
    pub now: DateTime<Utc>,
    pub enqueued_revocation_epoch: u64,
    pub initiating_user: Principal,
    pub initiating_session_id: String,
    pub initiating_role: PrincipalRole,
    pub initiating_member: &'a RoomMember,
    pub acting_bot_principal: Principal,
    pub bot_member: &'a RoomMember,
    pub bot_definition: &'a BotDefinition,
    pub room_bot_grants: &'a RoomBotGrants,
    pub room_context: &'a RoomPolicyContext,
    pub room_capture_policy: Option<&'a RoomMemoryCapturePolicy>,
    pub requested_destination: Option<ProcessingDestination>,
    pub disclosure_authorization: Option<&'a DisclosureAuthorization>,
    pub disclosure_data_scope: Option<&'a str>,
    pub budget: TurnBudget,
    pub byte_budget_override: Option<usize>,
    pub allow_partial_truncation: bool,
    pub max_memory_items: usize,
    pub delegation: Option<&'a DelegationContext>,
    pub messages: Vec<RoomMessageInput>,
    pub artifacts: Vec<RoomArtifactInput>,
    pub tool_evidence: Vec<ToolEvidenceInput>,
    pub supplemental_evidence: Vec<SupplementalEvidenceInput>,
}

/// Assembled, structurally fenced, budget-compliant context ready for a
/// [`crate::harness::HarnessAdapter`] invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledContext {
    pub run_id: BotRunId,
    pub turn_id: TurnId,
    pub execution_generation: ExecutionGeneration,
    pub room_id: RoomId,
    pub bot_id: BotId,
    pub bot_version: BotVersion,
    pub policy_revision: Revision,
    pub prompt_payload: String,
    pub authorized_destination: ProcessingDestination,
    pub permitted_tools: Vec<EffectiveToolDefinition>,
    pub effective_capabilities: BTreeSet<BotCapability>,
    pub effective_budget: TurnBudget,
    pub receipt: ContextTruncationReceipt,
    pub memory_recall_records: Vec<MemoryRecallRecord>,
    pub excluded_unauthorized_count: usize,
    pub delegation_provenance: Option<DelegationProvenance>,
}

impl AssembledContext {
    /// Builds a typed [`HarnessExecutionRequest`] from this assembled context,
    /// binding the exact policy revision, authorized destination, effective
    /// budget, and fenced prompt payload.
    pub fn to_harness_request(
        &self,
        bot_definition: BotDefinition,
        disclosure_authorization: Option<DisclosureAuthorization>,
        disclosure_data_scope: Option<String>,
        approval_bindings: Vec<ApprovalBinding>,
        restrictions: ExecutionRestrictions,
        expected_output_type: BotOutputType,
    ) -> HarnessExecutionRequest {
        HarnessExecutionRequest {
            run_id: self.run_id.clone(),
            turn_id: self.turn_id.clone(),
            execution_generation: self.execution_generation,
            bot_definition,
            requested_destination: Some(self.authorized_destination.clone()),
            disclosure_authorization,
            disclosure_data_scope,
            active_policy_revision: self.policy_revision,
            approval_bindings,
            restrictions,
            budget: self.effective_budget,
            prompt_payload: self.prompt_payload.clone(),
            expected_output_type,
        }
    }
}

/// Fail-closed errors returned by [`ContextAssembler::assemble`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextAssemblyError {
    InvalidTimestamp,
    RoomExpired,
    MembershipDenied(MembershipError),
    MemberIdentityMismatch {
        role: &'static str,
    },
    RoomContextMismatch {
        expected: RoomId,
        actual: RoomId,
    },
    PolicyRevisionMismatch {
        expected: Revision,
        actual: Revision,
    },
    BotNotAuthorizedInRoom {
        bot_id: BotId,
        room_id: RoomId,
    },
    Attribution(AttributionError),
    PolicyDenied(Box<PolicyDenial>),
    RevocationDenied(Box<ReauthorizationDenied>),
    ProcessingPolicyDenied(ProcessingPolicyError),
    DelegationViolation(DelegationError),
    MemoryProviderFailed(MemoryQueryError),
    Fence(FenceError),
    Truncation(TruncationError),
}

impl From<MembershipError> for ContextAssemblyError {
    fn from(value: MembershipError) -> Self {
        Self::MembershipDenied(value)
    }
}

impl From<AttributionError> for ContextAssemblyError {
    fn from(value: AttributionError) -> Self {
        Self::Attribution(value)
    }
}

impl From<PolicyDenial> for ContextAssemblyError {
    fn from(value: PolicyDenial) -> Self {
        Self::PolicyDenied(Box::new(value))
    }
}

impl From<ReauthorizationDenied> for ContextAssemblyError {
    fn from(value: ReauthorizationDenied) -> Self {
        Self::RevocationDenied(Box::new(value))
    }
}

impl From<ProcessingPolicyError> for ContextAssemblyError {
    fn from(value: ProcessingPolicyError) -> Self {
        Self::ProcessingPolicyDenied(value)
    }
}

impl From<DelegationError> for ContextAssemblyError {
    fn from(value: DelegationError) -> Self {
        Self::DelegationViolation(value)
    }
}

impl From<MemoryQueryError> for ContextAssemblyError {
    fn from(value: MemoryQueryError) -> Self {
        Self::MemoryProviderFailed(value)
    }
}

impl From<FenceError> for ContextAssemblyError {
    fn from(value: FenceError) -> Self {
        Self::Fence(value)
    }
}

impl From<TruncationError> for ContextAssemblyError {
    fn from(value: TruncationError) -> Self {
        Self::Truncation(value)
    }
}

impl fmt::Display for ContextAssemblyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTimestamp => {
                f.write_str("assembly timestamp must be a non-negative SQLite-compatible UTC time")
            }
            Self::RoomExpired => {
                f.write_str("room is expired; context assembly is denied fail-closed")
            }
            Self::MembershipDenied(err) => err.fmt(f),
            Self::MemberIdentityMismatch { role } => {
                write!(f, "room member record does not match {role} principal")
            }
            Self::RoomContextMismatch { expected, actual } => {
                write!(
                    f,
                    "room policy context mismatch: expected {expected}, got {actual}"
                )
            }
            Self::PolicyRevisionMismatch { expected, actual } => {
                write!(
                    f,
                    "policy revision mismatch: expected {expected}, got {actual}"
                )
            }
            Self::BotNotAuthorizedInRoom { bot_id, room_id } => {
                write!(f, "bot {bot_id} is not authorized in room {room_id}")
            }
            Self::Attribution(err) => err.fmt(f),
            Self::PolicyDenied(denial) => denial.fmt(f),
            Self::RevocationDenied(denial) => denial.fmt(f),
            Self::ProcessingPolicyDenied(err) => err.fmt(f),
            Self::DelegationViolation(err) => err.fmt(f),
            Self::MemoryProviderFailed(err) => err.fmt(f),
            Self::Fence(err) => err.fmt(f),
            Self::Truncation(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ContextAssemblyError {}

/// Centralized fail-closed context assembler combining versioned bot
/// instructions, authorized room checkpoints, permitted messages/artifacts,
/// permitted memory items via [`MemoryQueryProvider`], effective permitted tool
/// definitions from [`ToolManifestRegistry`], untrusted-evidence fencing, and
/// deterministic truncation receipts.
pub struct ContextAssembler {
    policy_service: PolicyService,
    revocation_bus: Arc<RevocationBus>,
    memory_provider: Arc<dyn MemoryQueryProvider>,
}

impl fmt::Debug for ContextAssembler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextAssembler")
            .field("revocation_epoch", &self.revocation_bus.epoch())
            .finish()
    }
}

impl ContextAssembler {
    /// Creates a new `ContextAssembler` wired to a [`PolicyService`],
    /// [`RevocationBus`], and read-only [`MemoryQueryProvider`].
    pub fn new(
        policy_service: PolicyService,
        revocation_bus: Arc<RevocationBus>,
        memory_provider: Arc<dyn MemoryQueryProvider>,
    ) -> Self {
        Self {
            policy_service,
            revocation_bus,
            memory_provider,
        }
    }

    /// Creates a synthetic-mode `ContextAssembler` with an empty memory provider.
    pub fn synthetic(revocation_bus: Arc<RevocationBus>) -> Self {
        Self::new(
            PolicyService::new(PolicyMode::Synthetic),
            revocation_bus,
            Arc::new(EmptyMemoryQueryProvider),
        )
    }

    pub fn policy_service(&self) -> &PolicyService {
        &self.policy_service
    }

    pub fn revocation_bus(&self) -> &Arc<RevocationBus> {
        &self.revocation_bus
    }

    /// Assembles authorized, structurally fenced, budget-compliant context for
    /// a single [`BotRun`].
    pub fn assemble(
        &self,
        tool_registry: &ToolManifestRegistry,
        request: &ContextAssemblyRequest<'_>,
    ) -> Result<AssembledContext, ContextAssemblyError> {
        let now_epoch_ms = datetime_to_epoch_ms(request.now)?;

        // 1. Validate room lifecycle and active participant memberships.
        if !request.room_status.allows_reads() {
            return Err(ContextAssemblyError::RoomExpired);
        }
        if request.initiating_member.principal_id() != request.initiating_user.id()
            || request.initiating_member.kind() != PrincipalKind::Human
        {
            return Err(ContextAssemblyError::MemberIdentityMismatch {
                role: "initiating_user",
            });
        }
        if request.bot_member.principal_id() != request.acting_bot_principal.id()
            || request.bot_member.kind() != PrincipalKind::Bot
        {
            return Err(ContextAssemblyError::MemberIdentityMismatch { role: "acting_bot" });
        }
        request
            .initiating_member
            .authorize(RoomAction::ReadPermittedContent, request.room_status)?;
        request
            .bot_member
            .authorize(RoomAction::ReadPermittedContent, request.room_status)?;

        if request.room_context.room().id() != &request.room_id {
            return Err(ContextAssemblyError::RoomContextMismatch {
                expected: request.room_id.clone(),
                actual: request.room_context.room().id().clone(),
            });
        }
        if request.room_context.policy_revision() != request.policy_revision {
            return Err(ContextAssemblyError::PolicyRevisionMismatch {
                expected: request.policy_revision,
                actual: request.room_context.policy_revision(),
            });
        }
        if request.room_bot_grants.room_id() != &request.room_id {
            return Err(ContextAssemblyError::RoomContextMismatch {
                expected: request.room_id.clone(),
                actual: request.room_bot_grants.room_id().clone(),
            });
        }
        if request.room_bot_grants.policy_revision() != request.policy_revision {
            return Err(ContextAssemblyError::PolicyRevisionMismatch {
                expected: request.policy_revision,
                actual: request.room_bot_grants.policy_revision(),
            });
        }
        if !request
            .room_context
            .room()
            .has_member(request.initiating_user.id())
        {
            return Err(ContextAssemblyError::MembershipDenied(
                MembershipError::MemberNotActive {
                    principal_id: request.initiating_user.id().clone(),
                    status: RoomMemberStatus::Removed,
                },
            ));
        }
        if !request
            .room_context
            .allows_bot(request.bot_definition.bot_id())
        {
            return Err(ContextAssemblyError::BotNotAuthorizedInRoom {
                bot_id: request.bot_definition.bot_id().clone(),
                room_id: request.room_id.clone(),
            });
        }

        // 2. Construct and resolve server-authenticated BotActionAttribution.
        let attribution = BotActionAttribution::new(
            request.acting_bot_principal.clone(),
            request.bot_definition.bot_id().clone(),
            request.initiating_user.clone(),
            request.initiating_session_id.clone(),
            request.initiating_role,
            request.room_id.clone(),
            request.run_id.clone(),
        )?;
        let (resolved_caller, _caller_audit) =
            self.policy_service.resolve_caller(CallerResolutionInput {
                authenticated_session: Some(CallerIdentity::bot_action(attribution)),
                client_supplied_principal_ids: &[],
                surface: ProtectedSurface::Snapshot,
                operation: OperationKind::Read,
                policy_revision: request.policy_revision,
                timestamp_epoch_ms: now_epoch_ms,
            })?;

        // 3. Verify neither initiating principal nor acting bot is revoked or removed from room.
        let user_auth = WorkAuthorization {
            operation_id: format!("ctx_user_{}", request.run_id),
            owner_principal_id: request.initiating_user.id().clone(),
            acting_bot_id: Some(request.bot_definition.bot_id().clone()),
            room_id: Some(request.room_id.clone()),
            binding_id: None,
            account_ref: None,
            grant_id: None,
            required_scopes: BTreeSet::new(),
            disclosure_id: None,
            expected_content_sha256: None,
            expected_audience_scope: None,
            policy_version: request.policy_revision.get(),
            enqueued_epoch: request.enqueued_revocation_epoch,
        };
        let user_proof = self
            .revocation_bus
            .reauthorize_pre_execution(&user_auth, request.now)?;

        let bot_auth = WorkAuthorization {
            operation_id: format!("ctx_bot_{}", request.run_id),
            owner_principal_id: request.acting_bot_principal.id().clone(),
            acting_bot_id: None,
            room_id: Some(request.room_id.clone()),
            binding_id: None,
            account_ref: None,
            grant_id: None,
            required_scopes: BTreeSet::new(),
            disclosure_id: None,
            expected_content_sha256: None,
            expected_audience_scope: None,
            policy_version: request.policy_revision.get(),
            enqueued_epoch: request.enqueued_revocation_epoch,
        };
        let _bot_proof = self
            .revocation_bus
            .reauthorize_pre_execution(&bot_auth, request.now)?;

        // 4. Resolve room-narrowed bot permissions and authorize processing destination
        //    through PolicyService::evaluate_destination (enforcing external disclosure
        //    authorizer == initiating_user ownership and v1 paid-API refusal).
        let base_permissions =
            EffectiveBotPermissions::resolve(request.bot_definition, request.room_bot_grants);
        let candidate_destination = request.requested_destination.clone().unwrap_or_else(|| {
            base_permissions
                .effective_processing_policy()
                .default_destination()
                .clone()
        });
        let destination_grant =
            self.policy_service
                .evaluate_destination(&DestinationCheckRequest {
                    caller: resolved_caller.clone(),
                    destination: candidate_destination,
                    policy: base_permissions.effective_processing_policy().clone(),
                    requested_data_scope: request.disclosure_data_scope.unwrap_or("").to_owned(),
                    disclosure_authorization: request.disclosure_authorization.cloned(),
                    active_policy_revision: request.policy_revision,
                    room_id: Some(request.room_id.clone()),
                    object_id: None,
                    timestamp_epoch_ms: now_epoch_ms,
                })?;
        let authorized_destination = destination_grant.destination;

        // 5. Enforce delegation bindings and strict non-expansion if this is a handoff run.
        let mut effective_capabilities = base_permissions.effective_capabilities().clone();
        let mut effective_tool_ids = base_permissions.effective_tools().clone();
        let mut effective_history =
            EffectiveHistoryWindow::from_boundary(request.initiating_member.history_boundary())
                .intersect(EffectiveHistoryWindow::from_boundary(
                    request.bot_member.history_boundary(),
                ));
        let mut effective_cutoff_seq = request.input_cutoff_seq;
        let effective_budget = request.budget;
        let mut delegation_provenance = None;

        if let Some(delegation) = request.delegation {
            verify_delegation_binding(request, delegation)?;
            effective_capabilities = effective_capabilities
                .intersection(delegation.allowed_capabilities())
                .copied()
                .collect();
            effective_tool_ids = effective_tool_ids
                .intersection(delegation.allowed_tools())
                .cloned()
                .collect();
            effective_history = effective_history.intersect(delegation.effective_history_window());
            effective_cutoff_seq = effective_cutoff_seq.min(delegation.input_cutoff_seq());
            delegation_provenance = Some(DelegationProvenance {
                handoff_id: delegation.handoff_id().as_str().to_owned(),
                parent_run_id: delegation.parent_run_id().as_str().to_owned(),
                delegating_bot_id: delegation.delegating_bot_id().as_str().to_owned(),
                recipient_bot_id: delegation.recipient_bot_id().as_str().to_owned(),
                hop_depth: delegation.hop_depth(),
                max_handoff_hops: delegation.max_handoff_hops(),
            });
        }
        effective_history = effective_history.cap_at_cutoff(effective_cutoff_seq);

        // 6. Resolve effective operator-approved, enabled, destination-compatible tool definitions.
        let permitted_tools = resolve_effective_tool_definitions(
            tool_registry,
            &effective_tool_ids,
            &effective_capabilities,
            &authorized_destination,
        );

        // 7. Render the trusted policy section (system directive + versioned instructions + tools).
        let bot_instructions_digest = sha256_utf8(request.bot_definition.instructions());
        let trusted_policy_section = render_trusted_policy_header(
            request,
            effective_cutoff_seq,
            &bot_instructions_digest,
            &authorized_destination,
            &effective_capabilities,
            &permitted_tools,
            delegation_provenance.as_ref(),
        )?;

        // 8. Authorize and collect untrusted evidence candidates fail-closed.
        let mut candidates: Vec<BudgetCandidate> = Vec::new();
        let mut excluded_unauthorized_count = 0usize;
        let mut memory_recall_records: Vec<MemoryRecallRecord> = Vec::new();

        // 8a. Delegation handoff brief (fenced strictly as untrusted HandoffNote).
        if let Some(delegation) = request.delegation {
            let mut metadata = BTreeMap::new();
            metadata.insert(
                "handoff_id".to_owned(),
                delegation.handoff_id().as_str().to_owned(),
            );
            metadata.insert(
                "from_bot".to_owned(),
                delegation.delegating_bot_id().as_str().to_owned(),
            );
            metadata.insert("hop_depth".to_owned(), delegation.hop_depth().to_string());
            let ref_id = format!("handoff:{}", delegation.handoff_id());
            candidates.push(BudgetCandidate {
                input: FencedEvidenceInput {
                    ref_id: ref_id.clone(),
                    kind: UntrustedEvidenceKind::HandoffNote,
                    metadata,
                    body: delegation.handoff_brief().to_owned(),
                },
                priority: ContextPriority::TriggeringInput,
                recency_key: u64::MAX,
                display_order: (0, 0, ref_id),
            });
        }

        // 8b. Authorized room messages within room, policy, and history watermark.
        let can_read_room = effective_capabilities.contains(&BotCapability::ReadRoomContext);
        for msg in &request.messages {
            if !can_read_room
                || msg.revoked
                || msg.room_id != request.room_id
                || !effective_history.permits_seq(msg.room_seq)
                || (request.delegation.is_some()
                    && matches!(msg.visibility, ObjectVisibility::Private { .. }))
            {
                excluded_unauthorized_count += 1;
                continue;
            }
            if !self.authorize_object(
                &resolved_caller,
                &msg.message_id,
                ProtectedSurface::Snapshot,
                msg.visibility.clone(),
                request,
                now_epoch_ms,
            ) {
                excluded_unauthorized_count += 1;
                continue;
            }

            let mut metadata = BTreeMap::new();
            metadata.insert("seq".to_owned(), msg.room_seq.to_string());
            metadata.insert(
                "author".to_owned(),
                msg.author_principal_id.as_str().to_owned(),
            );
            if let Some(marker) = msg.mandatory_marker {
                metadata.insert("marker".to_owned(), marker.as_str().to_owned());
            }
            if msg.is_triggering_message {
                metadata.insert("triggering".to_owned(), "true".to_owned());
            }

            let priority = match msg.mandatory_marker {
                Some(marker) => marker.to_priority(),
                None if msg.is_triggering_message => ContextPriority::TriggeringInput,
                None => ContextPriority::RoomMessage,
            };
            let ref_id = format!("msg:{}", msg.message_id);
            let body = format!(
                "[seq={} author={}] {}",
                msg.room_seq, msg.author_display_name, msg.body
            );
            candidates.push(BudgetCandidate {
                input: FencedEvidenceInput {
                    ref_id: ref_id.clone(),
                    kind: UntrustedEvidenceKind::RoomMessage,
                    metadata,
                    body,
                },
                priority,
                recency_key: msg.room_seq,
                display_order: (1, msg.room_seq, ref_id),
            });
        }

        // 8c. Authorized room artifacts within room, policy, and history watermark.
        for art in &request.artifacts {
            if !can_read_room
                || art.revoked
                || art.room_id != request.room_id
                || !effective_history.permits_seq(art.room_seq)
                || (request.delegation.is_some()
                    && matches!(art.visibility, ObjectVisibility::Private { .. }))
            {
                excluded_unauthorized_count += 1;
                continue;
            }
            if !self.authorize_object(
                &resolved_caller,
                &art.artifact_id,
                ProtectedSurface::Artifact,
                art.visibility.clone(),
                request,
                now_epoch_ms,
            ) {
                excluded_unauthorized_count += 1;
                continue;
            }

            let mut metadata = BTreeMap::new();
            metadata.insert("seq".to_owned(), art.room_seq.to_string());
            metadata.insert("artifact_kind".to_owned(), art.artifact_kind.clone());
            if let Some(marker) = art.mandatory_marker {
                metadata.insert("marker".to_owned(), marker.as_str().to_owned());
            }

            let priority = match art.mandatory_marker {
                Some(marker) => marker.to_priority(),
                None => ContextPriority::RoomArtifact,
            };
            let ref_id = format!("art:{}", art.artifact_id);
            let body = format!("{}\n{}", art.title, art.content);
            candidates.push(BudgetCandidate {
                input: FencedEvidenceInput {
                    ref_id: ref_id.clone(),
                    kind: UntrustedEvidenceKind::RoomArtifact,
                    metadata,
                    body,
                },
                priority,
                recency_key: art.room_seq,
                display_order: (2, art.room_seq, ref_id),
            });
        }

        // 8d. Authorized persistent memory via injected MemoryQueryProvider.
        if effective_capabilities.contains(&BotCapability::ReadMemory) {
            let mut allowed_scopes = BTreeSet::from([
                MemoryScope::UserBot,
                MemoryScope::RoomShared,
                MemoryScope::RoomBot,
            ]);
            let room_recall_enabled = request
                .room_capture_policy
                .is_some_and(|p| p.room_id() == &request.room_id && p.memory_recall_enabled());
            if !room_recall_enabled {
                allowed_scopes.remove(&MemoryScope::RoomShared);
                allowed_scopes.remove(&MemoryScope::RoomBot);
            }
            if let Some(delegation) = request.delegation {
                allowed_scopes = allowed_scopes
                    .intersection(delegation.allowed_memory_scopes())
                    .copied()
                    .collect();
            }

            if !allowed_scopes.is_empty() && request.max_memory_items > 0 {
                let query = MemoryQueryRequest {
                    room_id: request.room_id.clone(),
                    initiating_user_id: request.initiating_user.id().clone(),
                    acting_bot_id: request.bot_definition.bot_id().clone(),
                    allowed_scopes: allowed_scopes.clone(),
                    policy_version: request.policy_revision,
                    now_epoch_ms,
                    max_items: request.max_memory_items,
                };
                let recalled_candidates = self.memory_provider.query_memories(&query)?;
                let recall_ctx = MemoryRecallContext {
                    room_context: Some(request.room_context),
                    room_capture_policy: request.room_capture_policy,
                    policy_version: request.policy_revision,
                    now_epoch_ms,
                };

                for item in recalled_candidates {
                    let record = authorize_memory_recall(
                        &self.policy_service,
                        &resolved_caller,
                        &item,
                        recall_ctx,
                    );
                    let scope_permitted = allowed_scopes.contains(&item.scope());
                    let owner_active = self.check_memory_owner_not_revoked(&item, request);
                    let allowed =
                        record.outcome == PolicyOutcome::Allow && scope_permitted && owner_active;
                    memory_recall_records.push(record);

                    if !allowed {
                        excluded_unauthorized_count += 1;
                        continue;
                    }

                    let mut metadata = BTreeMap::new();
                    metadata.insert("scope".to_owned(), item.scope().as_str().to_owned());
                    metadata.insert(
                        "confirmation_status".to_owned(),
                        item.confirmation_status().as_str().to_owned(),
                    );
                    metadata.insert("version".to_owned(), item.version().get().to_string());

                    let priority = match item.confirmation_status() {
                        MemoryConfirmationStatus::Confirmed => ContextPriority::MemoryConfirmed,
                        MemoryConfirmationStatus::Inferred => ContextPriority::MemoryInferred,
                    };
                    let ref_id = format!("mem:{}", item.memory_id());
                    let body = format!("subject: {}\n{}", item.subject(), item.content());
                    candidates.push(BudgetCandidate {
                        input: FencedEvidenceInput {
                            ref_id: ref_id.clone(),
                            kind: UntrustedEvidenceKind::MemoryItem,
                            metadata,
                            body,
                        },
                        priority,
                        recency_key: item.updated_at(),
                        display_order: (3, item.updated_at(), ref_id),
                    });
                }
            }
        }

        // 8e. Authorized tool EvidenceEnvelopes (cutoff, history, visibility, revocation & lineage checks).
        for tool_ev in &request.tool_evidence {
            if !self.authorize_tool_evidence(
                tool_ev,
                &resolved_caller,
                request,
                can_read_room,
                effective_history,
                effective_cutoff_seq,
                now_epoch_ms,
            ) {
                excluded_unauthorized_count += 1;
                continue;
            }

            let env = &tool_ev.envelope;
            let mut metadata = BTreeMap::new();
            metadata.insert("tool_id".to_owned(), env.tool_id.as_str().to_owned());
            metadata.insert(
                "tool_version".to_owned(),
                env.tool_version.as_str().to_owned(),
            );
            metadata.insert("visibility".to_owned(), env.visibility.as_str().to_owned());
            metadata.insert(
                "cache_status".to_owned(),
                env.cache_status.as_str().to_owned(),
            );
            if let Some(marker) = tool_ev.mandatory_marker {
                metadata.insert("marker".to_owned(), marker.as_str().to_owned());
            }

            let priority = match tool_ev.mandatory_marker {
                Some(marker) => marker.to_priority(),
                None => ContextPriority::ToolEvidence,
            };
            let ref_id = format!("ev:{}", env.evidence_id);
            let body = format_evidence_envelope_body(env);
            candidates.push(BudgetCandidate {
                input: FencedEvidenceInput {
                    ref_id: ref_id.clone(),
                    kind: UntrustedEvidenceKind::ToolResult,
                    metadata,
                    body,
                },
                priority,
                recency_key: tool_ev.recency_seq,
                display_order: (4, tool_ev.recency_seq, ref_id),
            });
        }

        // 8f. Authorized supplemental evidence (documents, web content, etc.).
        for supp in &request.supplemental_evidence {
            let cap_ok = match supp.kind {
                UntrustedEvidenceKind::Document => {
                    effective_capabilities.contains(&BotCapability::ReadDocuments)
                        || effective_capabilities.contains(&BotCapability::ReadRoomContext)
                }
                UntrustedEvidenceKind::WebContent => {
                    effective_capabilities.contains(&BotCapability::ReadDocuments)
                }
                _ => effective_capabilities.contains(&BotCapability::ReadRoomContext),
            };
            let room_scoped = matches!(supp.visibility, ObjectVisibility::Room { .. });
            let history_ok = if room_scoped {
                can_read_room && effective_history.permits_seq(supp.recency_seq)
            } else {
                supp.recency_seq <= effective_cutoff_seq
            };
            if !cap_ok
                || !history_ok
                || supp.revoked
                || (request.delegation.is_some()
                    && matches!(supp.visibility, ObjectVisibility::Private { .. }))
            {
                excluded_unauthorized_count += 1;
                continue;
            }
            if !self.authorize_object(
                &resolved_caller,
                &supp.ref_id,
                ProtectedSurface::Artifact,
                supp.visibility.clone(),
                request,
                now_epoch_ms,
            ) {
                excluded_unauthorized_count += 1;
                continue;
            }

            let mut metadata = BTreeMap::new();
            metadata.insert("source_locator".to_owned(), supp.source_locator.clone());
            if let Some(marker) = supp.mandatory_marker {
                metadata.insert("marker".to_owned(), marker.as_str().to_owned());
            }

            let priority = match supp.mandatory_marker {
                Some(marker) => marker.to_priority(),
                None => ContextPriority::SupplementalEvidence,
            };
            candidates.push(BudgetCandidate {
                input: FencedEvidenceInput {
                    ref_id: supp.ref_id.clone(),
                    kind: supp.kind,
                    metadata,
                    body: supp.content.clone(),
                },
                priority,
                recency_key: supp.recency_seq,
                display_order: (5, supp.recency_seq, supp.ref_id.clone()),
            });
        }

        // 9. Deterministic token/byte budgeting, fencing verification, and receipt creation.
        let mut budget_cfg =
            BudgetingConfig::from_token_budget(effective_budget.remaining_tokens())?;
        if let Some(byte_cap) = request.byte_budget_override {
            budget_cfg = BudgetingConfig::new(
                effective_budget.remaining_tokens(),
                byte_cap,
                request.allow_partial_truncation,
            )?;
        } else {
            budget_cfg.allow_partial_truncation = request.allow_partial_truncation;
        }

        let receipt_meta = ReceiptMetadata {
            input_cutoff_seq: effective_cutoff_seq,
            policy_revision: request.policy_revision,
            bot_instructions_version: request.bot_definition.version(),
            bot_instructions_digest,
            revocation_epoch: user_proof.checked_epoch,
        };

        let budgeted = select_and_budget_evidence(
            &trusted_policy_section,
            candidates,
            budget_cfg,
            receipt_meta,
        )?;

        Ok(AssembledContext {
            run_id: request.run_id.clone(),
            turn_id: request.turn_id.clone(),
            execution_generation: request.execution_generation,
            room_id: request.room_id.clone(),
            bot_id: request.bot_definition.bot_id().clone(),
            bot_version: request.bot_definition.version(),
            policy_revision: request.policy_revision,
            prompt_payload: budgeted.prompt_payload,
            authorized_destination,
            permitted_tools,
            effective_capabilities,
            effective_budget,
            receipt: budgeted.receipt,
            memory_recall_records,
            excluded_unauthorized_count,
            delegation_provenance,
        })
    }

    fn authorize_object(
        &self,
        caller: &ResolvedCaller,
        raw_object_id: &str,
        surface: ProtectedSurface,
        visibility: ObjectVisibility,
        request: &ContextAssemblyRequest<'_>,
        now_epoch_ms: u64,
    ) -> bool {
        let Ok(object_id) = ResourceId::parse(raw_object_id) else {
            return false;
        };
        let protected = ProtectedObject {
            object_id,
            surface,
            visibility,
            required_read_role: PrincipalRole::Reader,
            required_write_role: PrincipalRole::Owner,
        };
        self.policy_service
            .authorize_object_access(
                caller,
                &protected,
                Some(request.room_context),
                OperationKind::Read,
                request.policy_revision,
                now_epoch_ms,
            )
            .is_ok()
    }

    fn check_memory_owner_not_revoked(
        &self,
        item: &MemoryItem,
        request: &ContextAssemblyRequest<'_>,
    ) -> bool {
        let auth = WorkAuthorization {
            operation_id: format!("ctx_mem_{}", item.memory_id()),
            owner_principal_id: item.owner_principal_id().clone(),
            acting_bot_id: None,
            room_id: item.room_id().cloned(),
            binding_id: None,
            account_ref: None,
            grant_id: None,
            required_scopes: BTreeSet::new(),
            disclosure_id: None,
            expected_content_sha256: None,
            expected_audience_scope: None,
            policy_version: item.policy_version().get(),
            enqueued_epoch: request.enqueued_revocation_epoch,
        };
        self.revocation_bus
            .reauthorize_pre_execution(&auth, request.now)
            .is_ok()
    }

    #[allow(clippy::too_many_arguments)]
    fn authorize_tool_evidence(
        &self,
        input: &ToolEvidenceInput,
        caller: &ResolvedCaller,
        request: &ContextAssemblyRequest<'_>,
        can_read_room: bool,
        effective_history: EffectiveHistoryWindow,
        effective_cutoff_seq: u64,
        now_epoch_ms: u64,
    ) -> bool {
        let env = &input.envelope;
        if env.validate().is_err() {
            return false;
        }
        if env.revoked || env.visibility == EvidenceVisibility::RedactedAfterRevocation {
            return false;
        }
        if input.recency_seq > effective_cutoff_seq {
            return false;
        }
        if let Some(ref bound_room) = input.room_id {
            if bound_room != &request.room_id {
                return false;
            }
        }
        if let Some(ver) = input.policy_version {
            if ver != request.policy_revision.get() {
                return false;
            }
        }

        // Reauthorize underlying principal, binding, account, grant, or disclosure on RevocationBus.
        // Disclosures always bind strictly to request.room_id, active policy_revision, and exact
        // content digest + audience scope (reauthorize_pre_delivery).
        let auth = WorkAuthorization {
            operation_id: format!("ctx_ev_{}", env.evidence_id),
            owner_principal_id: input.owner_principal_id.clone(),
            acting_bot_id: Some(request.bot_definition.bot_id().clone()),
            room_id: Some(request.room_id.clone()),
            binding_id: input.source_binding_id.clone(),
            account_ref: input.source_account_ref.clone(),
            grant_id: input.source_grant_id.clone(),
            required_scopes: input.required_scopes.clone(),
            disclosure_id: input.source_disclosure_id.clone(),
            expected_content_sha256: input.expected_disclosure_content_sha256.clone(),
            expected_audience_scope: input.expected_disclosure_audience_scope,
            policy_version: request.policy_revision.get(),
            enqueued_epoch: request.enqueued_revocation_epoch,
        };
        let reauth_result = if let Some(ref disclosure_id) = input.source_disclosure_id {
            if input.expected_disclosure_content_sha256.is_none()
                || input.expected_disclosure_audience_scope.is_none()
            {
                return false;
            }
            let Some(stored_disclosure) = self.revocation_bus.get_disclosure(disclosure_id.trim())
            else {
                return false;
            };
            if stored_disclosure.policy_version != request.policy_revision.get() {
                return false;
            }
            self.revocation_bus
                .reauthorize_pre_delivery(&auth, request.now)
        } else {
            self.revocation_bus
                .reauthorize_pre_execution(&auth, request.now)
        };
        if reauth_result.is_err() {
            return false;
        }

        match env.visibility {
            EvidenceVisibility::RedactedAfterRevocation => false,
            EvidenceVisibility::Room => {
                if !can_read_room
                    || !effective_history.permits_seq(input.recency_seq)
                    || input.room_id.as_ref() != Some(&request.room_id)
                {
                    return false;
                }
                let visibility = ObjectVisibility::Room {
                    room_id: request.room_id.clone(),
                    owner: input.owner_principal_id.clone(),
                };
                self.authorize_object(
                    caller,
                    env.evidence_id.as_str(),
                    ProtectedSurface::ToolResult,
                    visibility,
                    request,
                    now_epoch_ms,
                )
            }
            EvidenceVisibility::PrivateOwner => {
                if let Some(delegation) = request.delegation {
                    if !delegation.permits_private_evidence(&env.evidence_id) {
                        return false;
                    }
                }
                let visibility = ObjectVisibility::Private {
                    owner: input.owner_principal_id.clone(),
                    allowed_bots: input.allowed_bots.clone(),
                };
                self.authorize_object(
                    caller,
                    env.evidence_id.as_str(),
                    ProtectedSurface::ToolResult,
                    visibility,
                    request,
                    now_epoch_ms,
                )
            }
        }
    }
}

fn verify_delegation_binding(
    request: &ContextAssemblyRequest<'_>,
    delegation: &DelegationContext,
) -> Result<(), DelegationError> {
    if request.run_id != *delegation.child_run_id() {
        return Err(DelegationError::BindingMismatch {
            field: "child_run_id",
        });
    }
    if request.turn_id != *delegation.turn_id() {
        return Err(DelegationError::BindingMismatch { field: "turn_id" });
    }
    if request.room_id != *delegation.room_id() {
        return Err(DelegationError::RoomMismatch {
            expected: delegation.room_id().clone(),
            actual: request.room_id.clone(),
        });
    }
    if request.initiating_user.id() != delegation.initiating_user_id() {
        return Err(DelegationError::BindingMismatch {
            field: "initiating_user_id",
        });
    }
    if request.bot_definition.bot_id() != delegation.recipient_bot_id() {
        return Err(DelegationError::BindingMismatch {
            field: "recipient_bot_id",
        });
    }
    if request.policy_revision != delegation.policy_revision() {
        return Err(DelegationError::PolicyRevisionMismatch {
            expected: delegation.policy_revision(),
            actual: request.policy_revision,
        });
    }
    if request.input_cutoff_seq > delegation.input_cutoff_seq() {
        return Err(DelegationError::InputCutoffExpansion {
            requested: request.input_cutoff_seq,
            parent_cutoff: delegation.input_cutoff_seq(),
        });
    }
    verify_budget_within(request.budget, delegation.budget())?;
    Ok(())
}

fn resolve_effective_tool_definitions(
    registry: &ToolManifestRegistry,
    effective_tool_ids: &BTreeSet<ToolId>,
    effective_capabilities: &BTreeSet<BotCapability>,
    destination: &ProcessingDestination,
) -> Vec<EffectiveToolDefinition> {
    let mut best_by_tool: BTreeMap<ToolId, &ToolManifest> = BTreeMap::new();

    for manifest in registry.list_dispatchable() {
        if !effective_tool_ids.contains(manifest.tool_id()) {
            continue;
        }
        if !manifest.allows_destination(destination) {
            continue;
        }
        if !tool_capability_satisfied(manifest, effective_capabilities) {
            continue;
        }

        best_by_tool
            .entry(manifest.tool_id().clone())
            .and_modify(|existing| {
                if manifest.semantic_version() > existing.semantic_version() {
                    *existing = manifest;
                }
            })
            .or_insert(manifest);
    }

    best_by_tool
        .into_values()
        .map(EffectiveToolDefinition::from_manifest)
        .collect()
}

fn tool_capability_satisfied(
    manifest: &ToolManifest,
    capabilities: &BTreeSet<BotCapability>,
) -> bool {
    if manifest.effect_class().is_derived_calculation()
        || manifest.tool_id().as_str() == TOOL_ID_DETERMINISTIC_CALCULATE
    {
        return capabilities.contains(&BotCapability::DeterministicCalculation);
    }
    match manifest.tool_id().as_str() {
        TOOL_ID_DOCUMENT_RETRIEVE => capabilities.contains(&BotCapability::ReadDocuments),
        TOOL_ID_PORTFOLIO_INSPECT => capabilities.contains(&BotCapability::InspectPortfolio),
        _ => true,
    }
}

fn render_trusted_policy_header(
    request: &ContextAssemblyRequest<'_>,
    effective_cutoff_seq: u64,
    bot_instructions_digest: &str,
    authorized_destination: &ProcessingDestination,
    effective_capabilities: &BTreeSet<BotCapability>,
    permitted_tools: &[EffectiveToolDefinition],
    delegation: Option<&DelegationProvenance>,
) -> Result<String, FenceError> {
    let mut attrs = BTreeMap::new();
    attrs.insert(
        "bot_id".to_owned(),
        request.bot_definition.bot_id().as_str().to_owned(),
    );
    attrs.insert(
        "bot_version".to_owned(),
        request.bot_definition.version().get().to_string(),
    );
    attrs.insert("room_id".to_owned(), request.room_id.as_str().to_owned());
    attrs.insert(
        "policy_revision".to_owned(),
        request.policy_revision.get().to_string(),
    );
    attrs.insert(
        "input_cutoff_seq".to_owned(),
        effective_cutoff_seq.to_string(),
    );
    attrs.insert(
        "instructions_digest".to_owned(),
        bot_instructions_digest.to_owned(),
    );

    let dest_label = match authorized_destination {
        ProcessingDestination::Local { endpoint_id } => format!("local:{endpoint_id}"),
        ProcessingDestination::External { destination_id } => format!("external:{destination_id}"),
        ProcessingDestination::PaidApi {
            provider_id,
            destination_id,
        } => format!("paid_api:{provider_id}:{destination_id}"),
    };

    let caps: Vec<&str> = effective_capabilities
        .iter()
        .map(|cap| cap.as_str())
        .collect();

    let mut body = String::new();
    body.push_str(&format!(
        "BOT_ROLE: {}\nDESTINATION: {}\nEFFECTIVE_CAPABILITIES: [{}]\n",
        request.bot_definition.role(),
        dest_label,
        caps.join(", ")
    ));
    if let Some(prov) = delegation {
        body.push_str(&format!(
            "DELEGATION: handoff_id={} parent_run={} from_bot={} hop={}/{}\n",
            prov.handoff_id,
            prov.parent_run_id,
            prov.delegating_bot_id,
            prov.hop_depth,
            prov.max_handoff_hops
        ));
    }
    body.push_str("\nBOT_INSTRUCTIONS:\n");
    body.push_str(request.bot_definition.instructions());

    body.push_str("\n\nPERMITTED_TOOLS:\n");
    if permitted_tools.is_empty() {
        body.push_str("- none\n");
    } else {
        for tool in permitted_tools {
            body.push_str(&format!(
                "- {}@{} ({}, approval_required={}): {} | input: {} | output: {}\n",
                tool.tool_id,
                tool.version,
                tool.effect_class,
                tool.approval_required,
                tool.description,
                tool.input_schema_summary,
                tool.output_schema_summary,
            ));
        }
    }

    render_trusted_policy_section(&attrs, &body)
}

fn format_evidence_envelope_body(env: &EvidenceEnvelope) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "tool={}@{} call_id={} observation_time={} retrieved_at={}\n",
        env.tool_id, env.tool_version, env.call_id, env.observation_time, env.retrieved_at
    ));
    let locators: Vec<&str> = env.source_refs.iter().map(|s| s.locator.as_str()).collect();
    out.push_str(&format!("source_refs=[{}]\n", locators.join(", ")));
    if !env.warnings.is_empty() {
        out.push_str(&format!("warnings=[{}]\n", env.warnings.join("; ")));
    }
    if let Some(lineage) = &env.calculation_lineage {
        let inputs: Vec<&str> = lineage
            .input_evidence_ids
            .iter()
            .map(EvidenceId::as_str)
            .collect();
        out.push_str(&format!(
            "calculation_lineage: id={} name={} version={} formula={} inputs=[{}]\n",
            lineage.calculation_id,
            lineage.calculation_name,
            lineage.calculation_version,
            lineage.formula_summary,
            inputs.join(", ")
        ));
    }
    let serialized = serde_json::to_string(&env.output).unwrap_or_else(|_| "{}".to_owned());
    out.push_str("output=");
    out.push_str(&serialized);
    out
}

fn datetime_to_epoch_ms(dt: DateTime<Utc>) -> Result<u64, ContextAssemblyError> {
    let millis = dt.timestamp_millis();
    if millis < 0 {
        return Err(ContextAssemblyError::InvalidTimestamp);
    }
    Ok(millis as u64)
}

fn sha256_utf8(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    debug_assert!(!contains_sensitive_marker(&out));
    out
}
