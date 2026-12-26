//! Strict 6-layer intersection authority evaluation, injectable
//! `ApprovalVerifier` seam and pre-disclosure authorization checks (R007, D005).
//!
//! Effective tool authority is computed strictly as the intersection of:
//! 1. Initiating delegation
//! 2. Service ownership and scopes
//! 3. Room policy and active membership
//! 4. Bot capabilities (declared capabilities ∩ room bot grants)
//! 5. Tool grants (version, scope and destination allowlists)
//! 6. Required invocation-bound approvals (`ApprovalVerifier`)
//!
//! Missing authority in any single layer denies execution fail-closed.
//! Read permission on private data never authorizes room disclosure without
//! separate pre-disclosure authorization across every layer and a distinct
//! single-use disclosure approval.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Mutex;

use terminalq_domain::approval::{
    ApprovalError, ApprovalId, ApprovalInvocation, ApprovalRequest, ApprovalStatus,
    CanonicalArgsDigest, DisclosureAudience,
};
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotId, BotVersion, EffectiveBotPermissions,
    ProcessingDestination, ProcessingPolicy, RoomBotGrants, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{
    AttributionError, BotActionAttribution, PrincipalRole, ServiceScope,
};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_domain::room_policy::RoomStatus;

use crate::tools::evidence::{EvidenceId, EvidenceVisibility};
use crate::tools::manifest::{ToolEffectClass, ToolManifest, ToolManifestKey};
use crate::tools::readonly::{
    TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE, TOOL_ID_PORTFOLIO_INSPECT,
};

// ---------------------------------------------------------------------------
// Layer 1: Initiating delegation
// ---------------------------------------------------------------------------

/// Specification for constructing a validated [`InitiatingDelegation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitiatingDelegationSpec {
    pub acting_bot_principal: Principal,
    pub acting_bot_id: BotId,
    pub acting_bot_version: BotVersion,
    pub initiating_user: Principal,
    pub initiating_session_id: String,
    pub initiating_role: PrincipalRole,
    pub room_id: RoomId,
    pub turn_id: TurnId,
    pub run_id: BotRunId,
    pub execution_generation: ExecutionGeneration,
    pub delegated_capabilities: BTreeSet<BotCapability>,
    pub delegated_tools: BTreeSet<ToolId>,
    pub delegated_scopes: BTreeSet<ServiceScope>,
    pub processing_policy: ProcessingPolicy,
    pub allow_room_disclosure: bool,
    pub active: bool,
}

/// Validated initiating-user delegation authority for a specific bot run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitiatingDelegation {
    acting_bot_principal: Principal,
    acting_bot_id: BotId,
    acting_bot_version: BotVersion,
    initiating_user: Principal,
    initiating_session_id: String,
    initiating_role: PrincipalRole,
    room_id: RoomId,
    turn_id: TurnId,
    run_id: BotRunId,
    execution_generation: ExecutionGeneration,
    delegated_capabilities: BTreeSet<BotCapability>,
    delegated_tools: BTreeSet<ToolId>,
    delegated_scopes: BTreeSet<ServiceScope>,
    processing_policy: ProcessingPolicy,
    allow_room_disclosure: bool,
    active: bool,
}

impl InitiatingDelegation {
    /// Validates human initiating principal, distinct bot principal and
    /// non-blank session attribution before constructing the delegation layer.
    pub fn new(spec: InitiatingDelegationSpec) -> Result<Self, AttributionError> {
        let _ = BotActionAttribution::new(
            spec.acting_bot_principal.clone(),
            spec.acting_bot_id.clone(),
            spec.initiating_user.clone(),
            spec.initiating_session_id.clone(),
            spec.initiating_role,
            spec.room_id.clone(),
            spec.run_id.clone(),
        )?;
        Ok(Self {
            acting_bot_principal: spec.acting_bot_principal,
            acting_bot_id: spec.acting_bot_id,
            acting_bot_version: spec.acting_bot_version,
            initiating_user: spec.initiating_user,
            initiating_session_id: spec.initiating_session_id,
            initiating_role: spec.initiating_role,
            room_id: spec.room_id,
            turn_id: spec.turn_id,
            run_id: spec.run_id,
            execution_generation: spec.execution_generation,
            delegated_capabilities: spec.delegated_capabilities,
            delegated_tools: spec.delegated_tools,
            delegated_scopes: spec.delegated_scopes,
            processing_policy: spec.processing_policy,
            allow_room_disclosure: spec.allow_room_disclosure,
            active: spec.active,
        })
    }

    pub fn acting_bot_principal(&self) -> &Principal {
        &self.acting_bot_principal
    }

    pub fn acting_bot_id(&self) -> &BotId {
        &self.acting_bot_id
    }

    pub const fn acting_bot_version(&self) -> BotVersion {
        self.acting_bot_version
    }

    pub fn initiating_user(&self) -> &Principal {
        &self.initiating_user
    }

    pub fn initiating_session_id(&self) -> &str {
        &self.initiating_session_id
    }

    pub const fn initiating_role(&self) -> PrincipalRole {
        self.initiating_role
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub fn turn_id(&self) -> &TurnId {
        &self.turn_id
    }

    pub fn run_id(&self) -> &BotRunId {
        &self.run_id
    }

    pub const fn execution_generation(&self) -> ExecutionGeneration {
        self.execution_generation
    }

    pub fn delegated_capabilities(&self) -> &BTreeSet<BotCapability> {
        &self.delegated_capabilities
    }

    pub fn delegated_tools(&self) -> &BTreeSet<ToolId> {
        &self.delegated_tools
    }

    pub fn delegated_scopes(&self) -> &BTreeSet<ServiceScope> {
        &self.delegated_scopes
    }

    pub fn processing_policy(&self) -> &ProcessingPolicy {
        &self.processing_policy
    }

    pub const fn allows_room_disclosure(&self) -> bool {
        self.allow_room_disclosure
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Mutable helper for tests and revocation transitions.
    pub fn deactivate(&mut self) {
        self.active = false;
    }

    pub fn set_allow_room_disclosure(&mut self, allow: bool) {
        self.allow_room_disclosure = allow;
    }

    pub fn remove_delegated_tool(&mut self, tool_id: &ToolId) -> bool {
        self.delegated_tools.remove(tool_id)
    }

    pub fn remove_delegated_capability(&mut self, capability: BotCapability) -> bool {
        self.delegated_capabilities.remove(&capability)
    }

    pub fn remove_delegated_scope(&mut self, scope: &ServiceScope) -> bool {
        self.delegated_scopes.remove(scope)
    }

    /// Converts to domain [`BotActionAttribution`].
    pub fn to_bot_action_attribution(&self) -> Result<BotActionAttribution, AttributionError> {
        BotActionAttribution::new(
            self.acting_bot_principal.clone(),
            self.acting_bot_id.clone(),
            self.initiating_user.clone(),
            self.initiating_session_id.clone(),
            self.initiating_role,
            self.room_id.clone(),
            self.run_id.clone(),
        )
    }
}

// ---------------------------------------------------------------------------
// Layer 2: Service ownership and scopes
// ---------------------------------------------------------------------------

/// Service binding ownership, active state and granted read-only scopes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceBindingGrant {
    pub service_id: String,
    pub owner_principal_id: PrincipalId,
    pub granted_scopes: BTreeSet<ServiceScope>,
    pub revoked: bool,
    pub allow_room_disclosure: bool,
}

/// Service ownership and scope layer indexed by service dependency slug.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ServiceAuthority {
    bindings: BTreeMap<String, ServiceBindingGrant>,
}

impl ServiceAuthority {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_binding(mut self, binding: ServiceBindingGrant) -> Self {
        self.bindings.insert(binding.service_id.clone(), binding);
        self
    }

    pub fn insert(&mut self, binding: ServiceBindingGrant) -> Option<ServiceBindingGrant> {
        self.bindings.insert(binding.service_id.clone(), binding)
    }

    pub fn get(&self, service_id: &str) -> Option<&ServiceBindingGrant> {
        self.bindings.get(service_id)
    }

    pub fn get_mut(&mut self, service_id: &str) -> Option<&mut ServiceBindingGrant> {
        self.bindings.get_mut(service_id)
    }

    pub fn revoke(&mut self, service_id: &str) -> bool {
        match self.bindings.get_mut(service_id) {
            Some(binding) => {
                binding.revoked = true;
                true
            }
            None => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Layer 3: Room policy and active membership
// ---------------------------------------------------------------------------

/// Authoritative room policy, lifecycle status and live membership layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomAuthority {
    pub room: Room,
    pub status: RoomStatus,
    pub policy_revision: Revision,
    pub bot_member_active: bool,
    pub allowed_capabilities: BTreeSet<BotCapability>,
    pub allowed_tools: BTreeSet<ToolId>,
    pub allowed_scopes: BTreeSet<ServiceScope>,
    pub processing_policy: ProcessingPolicy,
    pub allow_private_data_disclosure: bool,
}

// ---------------------------------------------------------------------------
// Layer 4: Bot capabilities (declared ∩ room bot grants)
// ---------------------------------------------------------------------------

/// Immutable versioned bot definition paired with room-narrowed bot grants and
/// live operator enablement status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotAuthority {
    pub definition: BotDefinition,
    pub enabled: bool,
    pub room_grants: RoomBotGrants,
    pub allowed_scopes: BTreeSet<ServiceScope>,
    pub allow_room_disclosure: bool,
}

impl BotAuthority {
    /// Resolves room-narrowed effective bot permissions (`declared ∩ room_grants`).
    pub fn effective_permissions(&self) -> EffectiveBotPermissions {
        EffectiveBotPermissions::resolve(&self.definition, &self.room_grants)
    }
}

// ---------------------------------------------------------------------------
// Layer 5: Tool grants (exact versions, scopes, destinations, disclosure)
// ---------------------------------------------------------------------------

/// Explicit grant authorizing specific tool versions, scopes, local
/// destinations and optional room-disclosure eligibility for a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolGrant {
    pub tool_id: ToolId,
    pub allowed_versions: BTreeSet<ToolVersion>,
    pub granted_scopes: BTreeSet<ServiceScope>,
    pub allowed_destinations: BTreeSet<String>,
    pub allow_room_disclosure: bool,
}

/// Collection of active [`ToolGrant`]s indexed by [`ToolId`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ToolGrantSet {
    grants: BTreeMap<ToolId, ToolGrant>,
}

impl ToolGrantSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_grant(mut self, grant: ToolGrant) -> Self {
        self.grants.insert(grant.tool_id.clone(), grant);
        self
    }

    pub fn insert(&mut self, grant: ToolGrant) -> Option<ToolGrant> {
        self.grants.insert(grant.tool_id.clone(), grant)
    }

    pub fn get(&self, tool_id: &ToolId) -> Option<&ToolGrant> {
        self.grants.get(tool_id)
    }

    pub fn get_mut(&mut self, tool_id: &ToolId) -> Option<&mut ToolGrant> {
        self.grants.get_mut(tool_id)
    }

    pub fn remove(&mut self, tool_id: &ToolId) -> Option<ToolGrant> {
        self.grants.remove(tool_id)
    }

    pub fn granted_tool_ids(&self) -> BTreeSet<ToolId> {
        self.grants.keys().cloned().collect()
    }
}

// ---------------------------------------------------------------------------
// Combined live authority snapshot
// ---------------------------------------------------------------------------

/// Point-in-time authoritative state across all non-approval authority layers,
/// evaluated at queueing, immediately before execution, and immediately before
/// room disclosure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthoritySnapshot {
    pub delegation: InitiatingDelegation,
    pub active_run_generation: ExecutionGeneration,
    pub service: ServiceAuthority,
    pub room: RoomAuthority,
    pub bot: BotAuthority,
    pub tool_grants: ToolGrantSet,
}

// ---------------------------------------------------------------------------
// Layer 6: Injectable ApprovalVerifier trait seam
// ---------------------------------------------------------------------------

/// Verified approval metadata returned by [`ApprovalVerifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedApproval {
    pub approval_id: ApprovalId,
    pub authorizer_principal_id: PrincipalId,
    pub status: ApprovalStatus,
    pub disclosure_audience: DisclosureAudience,
    pub granted_scopes: Option<BTreeSet<ServiceScope>>,
    pub policy_revision: Revision,
    pub consumed: bool,
}

/// Fail-closed errors returned by [`ApprovalVerifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalVerificationError {
    NotFound {
        approval_id: ApprovalId,
    },
    DomainError {
        approval_id: ApprovalId,
        error: ApprovalError,
    },
    AuthorizerNotHumanOwner {
        approval_id: ApprovalId,
        expected: PrincipalId,
        actual: PrincipalId,
    },
    Revoked {
        approval_id: ApprovalId,
    },
    VerifierUnavailable {
        reason: String,
    },
}

impl ApprovalVerificationError {
    /// Machine-readable safe reason code suitable for sanitized receipts.
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "approval_not_found",
            Self::DomainError { error, .. } => match error {
                ApprovalError::AllowanceExhausted { .. } => "approval_allowance_exhausted",
                ApprovalError::Expired { .. } => "approval_expired",
                ApprovalError::NotApproved {
                    status: ApprovalStatus::Pending,
                } => "approval_pending",
                ApprovalError::NotApproved {
                    status: ApprovalStatus::Denied,
                } => "approval_denied",
                ApprovalError::NotApproved {
                    status: ApprovalStatus::Cancelled,
                } => "approval_cancelled",
                ApprovalError::NotApproved {
                    status: ApprovalStatus::Expired,
                } => "approval_expired",
                ApprovalError::NotApproved { .. } => "approval_not_approved",
                ApprovalError::PolicyRevisionMismatch { .. } => "approval_policy_revision_mismatch",
                ApprovalError::CanonicalArgsDigestMismatch { .. } => {
                    "approval_args_digest_mismatch"
                }
                ApprovalError::DisclosureAudienceMismatch { .. } => {
                    "approval_disclosure_audience_mismatch"
                }
                ApprovalError::DestinationMismatch { .. } => "approval_destination_mismatch",
                ApprovalError::ToolIdMismatch { .. }
                | ApprovalError::ToolVersionMismatch { .. } => "approval_tool_mismatch",
                ApprovalError::TargetMismatch { .. } => "approval_target_mismatch",
                ApprovalError::ActingPrincipalMismatch { .. } => "approval_principal_mismatch",
                ApprovalError::RunIdMismatch { .. } => "approval_run_mismatch",
                ApprovalError::BotSelfApprovalForbidden { .. } => "bot_self_approval_forbidden",
                _ => "approval_binding_mismatch",
            },
            Self::AuthorizerNotHumanOwner { .. } => "approval_authorizer_mismatch",
            Self::Revoked { .. } => "approval_revoked",
            Self::VerifierUnavailable { .. } => "approval_verifier_unavailable",
        }
    }
}

impl fmt::Display for ApprovalVerificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { approval_id } => {
                write!(f, "approval '{approval_id}' was not found")
            }
            Self::DomainError { approval_id, error } => {
                write!(f, "approval '{approval_id}' failed verification: {error}")
            }
            Self::AuthorizerNotHumanOwner {
                approval_id,
                expected,
                actual,
            } => write!(
                f,
                "approval '{approval_id}' authorizer '{actual}' does not match expected owner '{expected}'"
            ),
            Self::Revoked { approval_id } => {
                write!(f, "approval '{approval_id}' has been revoked")
            }
            Self::VerifierUnavailable { reason } => {
                write!(f, "approval verifier unavailable: {reason}")
            }
        }
    }
}

impl std::error::Error for ApprovalVerificationError {}

/// Injectable approval verification and atomic single-use consumption seam.
///
/// Production builds inject the SQLite `ApprovalStore` (T311) enforcing
/// `BEGIN IMMEDIATE` single-use consumption; tests may use
/// [`InMemoryApprovalVerifier`] or [`DenyAllApprovalVerifier`].
pub trait ApprovalVerifier: Send + Sync {
    /// Non-consuming verification used at queueing time and pre-consumption
    /// scope checks.
    fn verify_approval(
        &self,
        approval_id: &ApprovalId,
        invocation: &ApprovalInvocation,
        expected_owner: &PrincipalId,
    ) -> Result<VerifiedApproval, ApprovalVerificationError>;

    /// Atomic single-use validation and consumption invoked immediately before
    /// worker dispatch or immediately before private-data room disclosure.
    fn verify_and_consume_approval(
        &self,
        approval_id: &ApprovalId,
        invocation: &ApprovalInvocation,
        expected_owner: &PrincipalId,
    ) -> Result<VerifiedApproval, ApprovalVerificationError>;
}

/// Fail-closed default [`ApprovalVerifier`] that denies every approval lookup.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyAllApprovalVerifier;

impl ApprovalVerifier for DenyAllApprovalVerifier {
    fn verify_approval(
        &self,
        approval_id: &ApprovalId,
        _invocation: &ApprovalInvocation,
        _expected_owner: &PrincipalId,
    ) -> Result<VerifiedApproval, ApprovalVerificationError> {
        Err(ApprovalVerificationError::NotFound {
            approval_id: approval_id.clone(),
        })
    }

    fn verify_and_consume_approval(
        &self,
        approval_id: &ApprovalId,
        _invocation: &ApprovalInvocation,
        _expected_owner: &PrincipalId,
    ) -> Result<VerifiedApproval, ApprovalVerificationError> {
        Err(ApprovalVerificationError::NotFound {
            approval_id: approval_id.clone(),
        })
    }
}

#[derive(Debug, Clone)]
struct StoredApproval {
    request: ApprovalRequest,
    granted_scopes: Option<BTreeSet<ServiceScope>>,
    revoked: bool,
}

/// Thread-safe in-memory [`ApprovalVerifier`] backed by domain
/// [`ApprovalRequest`] invariants and mutex-serialized single-use consumption.
#[derive(Debug, Default)]
pub struct InMemoryApprovalVerifier {
    entries: Mutex<BTreeMap<ApprovalId, StoredApproval>>,
}

impl InMemoryApprovalVerifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces an approval request with optional explicit scope
    /// restriction.
    pub fn insert(
        &self,
        request: ApprovalRequest,
        granted_scopes: Option<BTreeSet<ServiceScope>>,
    ) -> Result<(), ApprovalVerificationError> {
        let mut guard =
            self.entries
                .lock()
                .map_err(|_| ApprovalVerificationError::VerifierUnavailable {
                    reason: "approval verifier lock poisoned".to_owned(),
                })?;
        guard.insert(
            request.id().clone(),
            StoredApproval {
                request,
                granted_scopes,
                revoked: false,
            },
        );
        Ok(())
    }

    /// Cancels an existing approval request (used to test invalidation between
    /// queueing and dispatch).
    pub fn cancel(&self, approval_id: &ApprovalId) -> Result<(), ApprovalVerificationError> {
        let mut guard =
            self.entries
                .lock()
                .map_err(|_| ApprovalVerificationError::VerifierUnavailable {
                    reason: "approval verifier lock poisoned".to_owned(),
                })?;
        let entry =
            guard
                .get_mut(approval_id)
                .ok_or_else(|| ApprovalVerificationError::NotFound {
                    approval_id: approval_id.clone(),
                })?;
        entry
            .request
            .cancel()
            .map_err(|error| ApprovalVerificationError::DomainError {
                approval_id: approval_id.clone(),
                error,
            })
    }

    /// Revokes an existing approval request so subsequent verification fails closed.
    pub fn revoke(&self, approval_id: &ApprovalId) -> Result<(), ApprovalVerificationError> {
        let mut guard =
            self.entries
                .lock()
                .map_err(|_| ApprovalVerificationError::VerifierUnavailable {
                    reason: "approval verifier lock poisoned".to_owned(),
                })?;
        let entry =
            guard
                .get_mut(approval_id)
                .ok_or_else(|| ApprovalVerificationError::NotFound {
                    approval_id: approval_id.clone(),
                })?;
        entry.revoked = true;
        Ok(())
    }

    /// Inspects the current status and `uses_consumed` count of an approval.
    pub fn inspect_status(
        &self,
        approval_id: &ApprovalId,
    ) -> Result<Option<(ApprovalStatus, u32)>, ApprovalVerificationError> {
        let guard =
            self.entries
                .lock()
                .map_err(|_| ApprovalVerificationError::VerifierUnavailable {
                    reason: "approval verifier lock poisoned".to_owned(),
                })?;
        Ok(guard
            .get(approval_id)
            .map(|entry| (entry.request.status(), entry.request.uses_consumed())))
    }

    fn verify_locked(
        entry: &mut StoredApproval,
        approval_id: &ApprovalId,
        invocation: &ApprovalInvocation,
        expected_owner: &PrincipalId,
        consume: bool,
    ) -> Result<VerifiedApproval, ApprovalVerificationError> {
        if entry.revoked {
            return Err(ApprovalVerificationError::Revoked {
                approval_id: approval_id.clone(),
            });
        }

        // Validate owner alignment before consuming single-use allowance.
        entry
            .request
            .validate_invocation(invocation)
            .map_err(|error| ApprovalVerificationError::DomainError {
                approval_id: approval_id.clone(),
                error,
            })?;

        let authorizer = entry
            .request
            .decision()
            .map(|decision| decision.authorizer().clone())
            .ok_or_else(|| ApprovalVerificationError::DomainError {
                approval_id: approval_id.clone(),
                error: ApprovalError::NotApproved {
                    status: entry.request.status(),
                },
            })?;
        if &authorizer != expected_owner {
            return Err(ApprovalVerificationError::AuthorizerNotHumanOwner {
                approval_id: approval_id.clone(),
                expected: expected_owner.clone(),
                actual: authorizer,
            });
        }

        if consume {
            entry
                .request
                .validate_and_consume(invocation)
                .map_err(|error| ApprovalVerificationError::DomainError {
                    approval_id: approval_id.clone(),
                    error,
                })?;
        }

        Ok(VerifiedApproval {
            approval_id: approval_id.clone(),
            authorizer_principal_id: authorizer,
            status: entry.request.status(),
            disclosure_audience: entry.request.binding().disclosure_audience().clone(),
            granted_scopes: entry.granted_scopes.clone(),
            policy_revision: entry.request.binding().policy_revision(),
            consumed: consume,
        })
    }
}

impl ApprovalVerifier for InMemoryApprovalVerifier {
    fn verify_approval(
        &self,
        approval_id: &ApprovalId,
        invocation: &ApprovalInvocation,
        expected_owner: &PrincipalId,
    ) -> Result<VerifiedApproval, ApprovalVerificationError> {
        let mut guard =
            self.entries
                .lock()
                .map_err(|_| ApprovalVerificationError::VerifierUnavailable {
                    reason: "approval verifier lock poisoned".to_owned(),
                })?;
        let entry =
            guard
                .get_mut(approval_id)
                .ok_or_else(|| ApprovalVerificationError::NotFound {
                    approval_id: approval_id.clone(),
                })?;
        Self::verify_locked(entry, approval_id, invocation, expected_owner, false)
    }

    fn verify_and_consume_approval(
        &self,
        approval_id: &ApprovalId,
        invocation: &ApprovalInvocation,
        expected_owner: &PrincipalId,
    ) -> Result<VerifiedApproval, ApprovalVerificationError> {
        let mut guard =
            self.entries
                .lock()
                .map_err(|_| ApprovalVerificationError::VerifierUnavailable {
                    reason: "approval verifier lock poisoned".to_owned(),
                })?;
        let entry =
            guard
                .get_mut(approval_id)
                .ok_or_else(|| ApprovalVerificationError::NotFound {
                    approval_id: approval_id.clone(),
                })?;
        Self::verify_locked(entry, approval_id, invocation, expected_owner, true)
    }
}

// ---------------------------------------------------------------------------
// Denial reasons and intersection evaluation results
// ---------------------------------------------------------------------------

/// Machine-readable denial reason across the 6 execution authority layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthorityDenialReason {
    DelegationInactive,
    StaleExecutionGeneration,
    DelegationToolDenied,
    DelegationCapabilityDenied,
    DelegationScopeDenied,
    RoomMismatch,
    RoomNotActive,
    PolicyRevisionMismatch,
    InitiatingUserNotRoomMember,
    BotNotRoomMember,
    RoomPolicyToolDenied,
    RoomPolicyCapabilityDenied,
    RoomPolicyScopeDenied,
    BotIdentityMismatch,
    BotDisabled,
    BotToolDenied,
    BotCapabilityDenied,
    BotScopeDenied,
    ToolGrantMissing,
    ToolVersionNotGranted,
    ToolGrantScopeDenied,
    ServiceBindingMissing,
    ServiceBindingRevoked,
    ServiceOwnershipMismatch,
    ServiceScopeDenied,
    ForbiddenOrUnsupportedScope,
    DestinationDenied,
    ApprovalRequired,
    ApprovalInvalid,
    ApprovalScopeDenied,
    ApprovalVerifierUnavailable,
}

impl AuthorityDenialReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DelegationInactive => "delegation_inactive",
            Self::StaleExecutionGeneration => "stale_execution_generation",
            Self::DelegationToolDenied => "delegation_tool_denied",
            Self::DelegationCapabilityDenied => "delegation_capability_denied",
            Self::DelegationScopeDenied => "delegation_scope_denied",
            Self::RoomMismatch => "room_mismatch",
            Self::RoomNotActive => "room_not_active",
            Self::PolicyRevisionMismatch => "policy_revision_mismatch",
            Self::InitiatingUserNotRoomMember => "initiating_user_not_room_member",
            Self::BotNotRoomMember => "bot_not_room_member",
            Self::RoomPolicyToolDenied => "room_policy_tool_denied",
            Self::RoomPolicyCapabilityDenied => "room_policy_capability_denied",
            Self::RoomPolicyScopeDenied => "room_policy_scope_denied",
            Self::BotIdentityMismatch => "bot_identity_mismatch",
            Self::BotDisabled => "bot_disabled",
            Self::BotToolDenied => "bot_tool_denied",
            Self::BotCapabilityDenied => "bot_capability_denied",
            Self::BotScopeDenied => "bot_scope_denied",
            Self::ToolGrantMissing => "tool_grant_missing",
            Self::ToolVersionNotGranted => "tool_version_not_granted",
            Self::ToolGrantScopeDenied => "tool_grant_scope_denied",
            Self::ServiceBindingMissing => "service_binding_missing",
            Self::ServiceBindingRevoked => "service_binding_revoked",
            Self::ServiceOwnershipMismatch => "service_ownership_mismatch",
            Self::ServiceScopeDenied => "service_scope_denied",
            Self::ForbiddenOrUnsupportedScope => "forbidden_or_unsupported_scope",
            Self::DestinationDenied => "destination_denied",
            Self::ApprovalRequired => "approval_required",
            Self::ApprovalInvalid => "approval_invalid",
            Self::ApprovalScopeDenied => "approval_scope_denied",
            Self::ApprovalVerifierUnavailable => "approval_verifier_unavailable",
        }
    }
}

impl fmt::Display for AuthorityDenialReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Sanitized fail-closed execution authority denial carrying no secrets or
/// private payload values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityDenial {
    pub reason: AuthorityDenialReason,
    pub detail_code: &'static str,
}

impl AuthorityDenial {
    pub const fn new(reason: AuthorityDenialReason) -> Self {
        Self {
            reason,
            detail_code: reason.as_str(),
        }
    }

    pub const fn with_detail(reason: AuthorityDenialReason, detail_code: &'static str) -> Self {
        Self {
            reason,
            detail_code,
        }
    }
}

impl fmt::Display for AuthorityDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "tool authority denied ({}: {})",
            self.reason.as_str(),
            self.detail_code
        )
    }
}

impl std::error::Error for AuthorityDenial {}

/// Resolved effective authority strictly narrowed by intersecting all 6 layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveAuthority {
    pub room_id: RoomId,
    pub policy_revision: Revision,
    pub acting_bot_id: BotId,
    pub acting_bot_version: BotVersion,
    pub initiating_user_id: PrincipalId,
    pub tool_key: ToolManifestKey,
    pub required_capabilities: BTreeSet<BotCapability>,
    pub effective_capabilities: BTreeSet<BotCapability>,
    pub effective_tools: BTreeSet<ToolId>,
    pub effective_scopes: BTreeSet<ServiceScope>,
    pub effective_destination: ProcessingDestination,
    pub verified_approval: Option<VerifiedApproval>,
}

/// Parameters for evaluating execution authority across all 6 layers.
#[derive(Debug, Clone)]
pub struct ExecutionAuthorityCheck<'a> {
    pub manifest: &'a ToolManifest,
    pub canonical_args_digest: &'a CanonicalArgsDigest,
    pub target_resource_id: &'a ResourceId,
    pub requested_destination: &'a ProcessingDestination,
    pub execution_disclosure_audience: &'a DisclosureAudience,
    pub execution_approval_id: Option<&'a ApprovalId>,
    pub require_approval: bool,
    pub additional_required_capabilities: &'a BTreeSet<BotCapability>,
    pub expected_policy_revision: Option<Revision>,
    pub now_epoch_ms: u64,
    pub consume_approval: bool,
}

/// Computes the required [`BotCapability`] set for a manifest plus any
/// invocation-specific extra capabilities.
pub fn required_capabilities_for_manifest(
    manifest: &ToolManifest,
    additional: &BTreeSet<BotCapability>,
) -> BTreeSet<BotCapability> {
    let mut required = additional.clone();
    match manifest.tool_id().as_str() {
        TOOL_ID_DOCUMENT_RETRIEVE => {
            required.insert(BotCapability::ReadDocuments);
        }
        TOOL_ID_PORTFOLIO_INSPECT => {
            required.insert(BotCapability::InspectPortfolio);
        }
        TOOL_ID_DETERMINISTIC_CALCULATE => {
            required.insert(BotCapability::DeterministicCalculation);
        }
        _ => match manifest.effect_class() {
            ToolEffectClass::DerivedCalculation => {
                required.insert(BotCapability::DeterministicCalculation);
            }
            ToolEffectClass::ReadOnly => {
                if manifest
                    .required_scopes()
                    .iter()
                    .any(|scope| scope.as_str() == "portfolio.read")
                {
                    required.insert(BotCapability::InspectPortfolio);
                } else {
                    required.insert(BotCapability::ReadRoomContext);
                }
            }
        },
    }
    required
}

/// Evaluates effective execution authority strictly as the intersection of:
/// 1. Initiating delegation
/// 2. Service ownership and scopes
/// 3. Room policy and active membership
/// 4. Bot capabilities (`BotDefinition ∩ RoomBotGrants`)
/// 5. Tool grants (`ToolGrantSet`)
/// 6. Required approvals (`ApprovalVerifier`)
///
/// Missing authority in any single layer denies execution fail-closed.
/// When `check.consume_approval` is true, single-use approval consumption
/// runs strictly after every non-consuming layer succeeds so failed checks
/// never burn a valid approval.
pub fn evaluate_execution_authority(
    check: &ExecutionAuthorityCheck<'_>,
    snapshot: &AuthoritySnapshot,
    approval_verifier: &dyn ApprovalVerifier,
) -> Result<EffectiveAuthority, AuthorityDenial> {
    let manifest = check.manifest;
    let tool_id = manifest.tool_id();
    let tool_version = manifest.version();
    let delegation = &snapshot.delegation;
    let room = &snapshot.room;
    let bot = &snapshot.bot;

    // -----------------------------------------------------------------------
    // Layer 1: Initiating delegation liveness and generation fencing
    // -----------------------------------------------------------------------
    if !delegation.is_active() {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::DelegationInactive,
        ));
    }
    if delegation.execution_generation() != snapshot.active_run_generation {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::StaleExecutionGeneration,
        ));
    }
    if delegation.initiating_user().kind() != PrincipalKind::Human
        || delegation.acting_bot_principal().kind() != PrincipalKind::Bot
    {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::DelegationInactive,
        ));
    }

    // -----------------------------------------------------------------------
    // Layer 3: Room lifecycle, policy revision and live membership
    // -----------------------------------------------------------------------
    if room.room.id() != delegation.room_id() {
        return Err(AuthorityDenial::new(AuthorityDenialReason::RoomMismatch));
    }
    if room.status != RoomStatus::Active {
        return Err(AuthorityDenial::new(AuthorityDenialReason::RoomNotActive));
    }
    if let Some(expected_rev) = check.expected_policy_revision {
        if room.policy_revision != expected_rev {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::PolicyRevisionMismatch,
            ));
        }
    }
    if !room.room.has_member(delegation.initiating_user().id()) {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::InitiatingUserNotRoomMember,
        ));
    }
    if !room.bot_member_active || !room.room.has_member(delegation.acting_bot_principal().id()) {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::BotNotRoomMember,
        ));
    }

    // -----------------------------------------------------------------------
    // Layer 4: Bot identity, enablement and room-narrowed permissions
    // -----------------------------------------------------------------------
    if !bot.enabled {
        return Err(AuthorityDenial::new(AuthorityDenialReason::BotDisabled));
    }
    if bot.definition.bot_id() != delegation.acting_bot_id()
        || bot.definition.version() != delegation.acting_bot_version()
    {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::BotIdentityMismatch,
        ));
    }
    if bot.room_grants.room_id() != room.room.id() {
        return Err(AuthorityDenial::new(AuthorityDenialReason::RoomMismatch));
    }
    if bot.room_grants.policy_revision() != room.policy_revision {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::PolicyRevisionMismatch,
        ));
    }
    let effective_bot = bot.effective_permissions();

    // -----------------------------------------------------------------------
    // Layer 5: Explicit ToolGrant presence and exact version allowlist
    // -----------------------------------------------------------------------
    let Some(tool_grant) = snapshot.tool_grants.get(tool_id) else {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::ToolGrantMissing,
        ));
    };
    if !tool_grant.allowed_versions.contains(tool_version) {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::ToolVersionNotGranted,
        ));
    }

    // -----------------------------------------------------------------------
    // Tool intersection across delegation ∩ room policy ∩ bot ∩ tool grants
    // -----------------------------------------------------------------------
    if !delegation.delegated_tools().contains(tool_id) {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::DelegationToolDenied,
        ));
    }
    if !room.allowed_tools.contains(tool_id) {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::RoomPolicyToolDenied,
        ));
    }
    if !effective_bot.can_use_tool(tool_id) {
        return Err(AuthorityDenial::new(AuthorityDenialReason::BotToolDenied));
    }

    let granted_tool_ids = snapshot.tool_grants.granted_tool_ids();
    let effective_tools: BTreeSet<ToolId> = delegation
        .delegated_tools()
        .iter()
        .filter(|id| {
            room.allowed_tools.contains(*id)
                && effective_bot.effective_tools().contains(*id)
                && granted_tool_ids.contains(*id)
        })
        .cloned()
        .collect();
    if !effective_tools.contains(tool_id) {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::ToolGrantMissing,
        ));
    }

    // -----------------------------------------------------------------------
    // Capability intersection across delegation ∩ room policy ∩ bot
    // -----------------------------------------------------------------------
    let required_capabilities =
        required_capabilities_for_manifest(manifest, check.additional_required_capabilities);

    for capability in &required_capabilities {
        if !delegation.delegated_capabilities().contains(capability) {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::DelegationCapabilityDenied,
            ));
        }
        if !room.allowed_capabilities.contains(capability) {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::RoomPolicyCapabilityDenied,
            ));
        }
        if !effective_bot.has_effective_capability(*capability) {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::BotCapabilityDenied,
            ));
        }
    }

    let effective_capabilities: BTreeSet<BotCapability> = delegation
        .delegated_capabilities()
        .iter()
        .filter(|cap| {
            room.allowed_capabilities.contains(*cap)
                && effective_bot.effective_capabilities().contains(*cap)
        })
        .copied()
        .collect();
    if !required_capabilities.is_subset(&effective_capabilities) {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::BotCapabilityDenied,
        ));
    }

    // -----------------------------------------------------------------------
    // Processing destination intersection (v1 local-only per D007)
    // -----------------------------------------------------------------------
    if !manifest.allows_destination(check.requested_destination) {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::DestinationDenied,
        ));
    }
    let intersected_processing = delegation
        .processing_policy()
        .intersect(&room.processing_policy)
        .intersect(effective_bot.effective_processing_policy());
    let authorized_destination = intersected_processing
        .authorize_destination(
            Some(check.requested_destination),
            None,
            None,
            room.policy_revision,
        )
        .map_err(|_| AuthorityDenial::new(AuthorityDenialReason::DestinationDenied))?;
    match &authorized_destination {
        ProcessingDestination::Local { endpoint_id } => {
            if !tool_grant.allowed_destinations.contains(endpoint_id) {
                return Err(AuthorityDenial::new(
                    AuthorityDenialReason::DestinationDenied,
                ));
            }
        }
        ProcessingDestination::External { .. } | ProcessingDestination::PaidApi { .. } => {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::DestinationDenied,
            ));
        }
    }

    // -----------------------------------------------------------------------
    // Layer 2: Service ownership and scope intersection
    // -----------------------------------------------------------------------
    let required_scopes = manifest.required_scopes();
    for scope in required_scopes {
        if scope.is_forbidden_write_scope() || !scope.is_supported_read_only() {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::ForbiddenOrUnsupportedScope,
            ));
        }
    }

    if !required_scopes.is_empty() && manifest.service_dependencies().is_empty() {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::ServiceBindingMissing,
        ));
    }

    let mut service_granted_scopes = BTreeSet::new();
    for dep in manifest.service_dependencies() {
        let Some(binding) = snapshot.service.get(dep) else {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::ServiceBindingMissing,
            ));
        };
        if binding.revoked {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::ServiceBindingRevoked,
            ));
        }
        if &binding.owner_principal_id != delegation.initiating_user().id() {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::ServiceOwnershipMismatch,
            ));
        }
        for scope in &binding.granted_scopes {
            if scope.is_supported_read_only() && !scope.is_forbidden_write_scope() {
                service_granted_scopes.insert(scope.clone());
            }
        }
    }

    for scope in required_scopes {
        if !delegation.delegated_scopes().contains(scope) {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::DelegationScopeDenied,
            ));
        }
        if !service_granted_scopes.contains(scope) {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::ServiceScopeDenied,
            ));
        }
        if !room.allowed_scopes.contains(scope) {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::RoomPolicyScopeDenied,
            ));
        }
        if !bot.allowed_scopes.contains(scope) {
            return Err(AuthorityDenial::new(AuthorityDenialReason::BotScopeDenied));
        }
        if !tool_grant.granted_scopes.contains(scope) {
            return Err(AuthorityDenial::new(
                AuthorityDenialReason::ToolGrantScopeDenied,
            ));
        }
    }

    let mut effective_scopes: BTreeSet<ServiceScope> = delegation
        .delegated_scopes()
        .iter()
        .filter(|scope| {
            scope.is_supported_read_only()
                && !scope.is_forbidden_write_scope()
                && service_granted_scopes.contains(*scope)
                && room.allowed_scopes.contains(*scope)
                && bot.allowed_scopes.contains(*scope)
                && tool_grant.granted_scopes.contains(*scope)
        })
        .cloned()
        .collect();

    if !required_scopes.is_subset(&effective_scopes) {
        return Err(AuthorityDenial::new(
            AuthorityDenialReason::ServiceScopeDenied,
        ));
    }

    // -----------------------------------------------------------------------
    // Layer 6: Required invocation-bound approvals (via ApprovalVerifier)
    // -----------------------------------------------------------------------
    let approval_required = manifest.approval_required() || check.require_approval;
    let verified_approval = match check.execution_approval_id {
        None => {
            if approval_required {
                return Err(AuthorityDenial::new(
                    AuthorityDenialReason::ApprovalRequired,
                ));
            }
            None
        }
        Some(approval_id) => {
            let invocation = ApprovalInvocation {
                run_id: delegation.run_id().clone(),
                tool_id: tool_id.clone(),
                tool_version: tool_version.clone(),
                canonical_args_digest: check.canonical_args_digest.clone(),
                target: check.target_resource_id.clone(),
                acting_principal: delegation.initiating_user().id().clone(),
                disclosure_audience: check.execution_disclosure_audience.clone(),
                destination: authorized_destination.clone(),
                invoked_at_epoch_ms: check.now_epoch_ms,
                policy_revision: room.policy_revision,
            };

            // Verify non-destructively first so scope mismatches never consume
            // an otherwise valid single-use approval.
            let preview = approval_verifier
                .verify_approval(approval_id, &invocation, delegation.initiating_user().id())
                .map_err(map_approval_verification_error)?;
            if let Some(approval_scopes) = &preview.granted_scopes {
                if !required_scopes.is_subset(approval_scopes) {
                    return Err(AuthorityDenial::new(
                        AuthorityDenialReason::ApprovalScopeDenied,
                    ));
                }
            }

            let verified = if check.consume_approval {
                approval_verifier
                    .verify_and_consume_approval(
                        approval_id,
                        &invocation,
                        delegation.initiating_user().id(),
                    )
                    .map_err(map_approval_verification_error)?
            } else {
                preview
            };

            if let Some(approval_scopes) = &verified.granted_scopes {
                effective_scopes.retain(|scope| approval_scopes.contains(scope));
                if !required_scopes.is_subset(&effective_scopes) {
                    return Err(AuthorityDenial::new(
                        AuthorityDenialReason::ApprovalScopeDenied,
                    ));
                }
            }

            Some(verified)
        }
    };

    Ok(EffectiveAuthority {
        room_id: room.room.id().clone(),
        policy_revision: room.policy_revision,
        acting_bot_id: delegation.acting_bot_id().clone(),
        acting_bot_version: delegation.acting_bot_version(),
        initiating_user_id: delegation.initiating_user().id().clone(),
        tool_key: manifest.key(),
        required_capabilities,
        effective_capabilities,
        effective_tools,
        effective_scopes,
        effective_destination: authorized_destination,
        verified_approval,
    })
}

fn map_approval_verification_error(err: ApprovalVerificationError) -> AuthorityDenial {
    match err {
        ApprovalVerificationError::VerifierUnavailable { .. } => AuthorityDenial::with_detail(
            AuthorityDenialReason::ApprovalVerifierUnavailable,
            err.reason_code(),
        ),
        other => AuthorityDenial::with_detail(
            AuthorityDenialReason::ApprovalInvalid,
            other.reason_code(),
        ),
    }
}

// ---------------------------------------------------------------------------
// Authoritative evidence visibility & post-dispatch revocation lookup seam
// ---------------------------------------------------------------------------

/// Authoritative visibility, revocation and audience binding of an evidence item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRecordStatus {
    pub visibility: EvidenceVisibility,
    pub revoked: bool,
    /// Originating room for `EvidenceVisibility::Room` records; required so a
    /// shared resolver cannot carry room visibility across different rooms.
    pub room_id: Option<RoomId>,
    /// Owning human principal for `EvidenceVisibility::PrivateOwner` records.
    pub owner_principal_id: Option<PrincipalId>,
}

impl EvidenceRecordStatus {
    /// Convenience constructor for a non-revoked room-scoped evidence item
    /// bound to its originating `room_id`.
    pub const fn room(room_id: RoomId) -> Self {
        Self {
            visibility: EvidenceVisibility::Room,
            revoked: false,
            room_id: Some(room_id),
            owner_principal_id: None,
        }
    }

    /// Convenience constructor for a non-revoked private evidence item bound
    /// to its human `owner_principal_id`.
    pub const fn private_owner(owner_principal_id: PrincipalId) -> Self {
        Self {
            visibility: EvidenceVisibility::PrivateOwner,
            revoked: false,
            room_id: None,
            owner_principal_id: Some(owner_principal_id),
        }
    }

    /// Convenience constructor for a revoked evidence item.
    pub const fn revoked() -> Self {
        Self {
            visibility: EvidenceVisibility::RedactedAfterRevocation,
            revoked: true,
            room_id: None,
            owner_principal_id: None,
        }
    }
}

/// Injectable authoritative evidence visibility and revocation lookup seam.
///
/// Used by `ToolBroker` to:
/// 1. Verify every `calculation_lineage.input_evidence_ids` entry so caller-
///    supplied `input_visibility: "room"` on derived calculations can never
///    downgrade private-origin or unverified/revoked inputs to `Room`.
/// 2. Detect post-dispatch revocation of produced or input evidence
///    immediately before disclosure.
pub trait EvidenceStatusResolver: Send + Sync {
    fn status_for(&self, evidence_id: &EvidenceId) -> Option<EvidenceRecordStatus>;
}

/// Fail-closed default [`EvidenceStatusResolver`] that treats every unknown
/// evidence reference as unverified (`None`).
#[derive(Debug, Default, Clone, Copy)]
pub struct FailClosedEvidenceStatusResolver;

impl EvidenceStatusResolver for FailClosedEvidenceStatusResolver {
    fn status_for(&self, _evidence_id: &EvidenceId) -> Option<EvidenceRecordStatus> {
        None
    }
}

/// Thread-safe in-memory [`EvidenceStatusResolver`] for deterministic tests
/// and local runtimes.
#[derive(Debug, Default)]
pub struct InMemoryEvidenceStatusResolver {
    records: Mutex<BTreeMap<EvidenceId, EvidenceRecordStatus>>,
}

impl InMemoryEvidenceStatusResolver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or updates the authoritative visibility and revocation state
    /// of an evidence item.
    pub fn set_status(&self, evidence_id: EvidenceId, status: EvidenceRecordStatus) {
        if let Ok(mut guard) = self.records.lock() {
            guard.insert(evidence_id, status);
        }
    }

    /// Marks an evidence item revoked so pre-disclosure checks withhold it.
    pub fn revoke(&self, evidence_id: &EvidenceId) {
        if let Ok(mut guard) = self.records.lock() {
            guard.insert(evidence_id.clone(), EvidenceRecordStatus::revoked());
        }
    }
}

impl EvidenceStatusResolver for InMemoryEvidenceStatusResolver {
    fn status_for(&self, evidence_id: &EvidenceId) -> Option<EvidenceRecordStatus> {
        match self.records.lock() {
            Ok(guard) => guard.get(evidence_id).cloned(),
            Err(_) => Some(EvidenceRecordStatus::revoked()),
        }
    }
}

// ---------------------------------------------------------------------------
// Pre-disclosure recheck authorization (separate from read-only execution)
// ---------------------------------------------------------------------------

/// Machine-readable denial reason raised during the pre-disclosure recheck.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisclosureDenialReason {
    EvidenceRevoked,
    DisclosureOwnerMismatch,
    AuthorityChanged(AuthorityDenialReason),
    RoomDisclosurePolicyDenied,
    DelegationDisclosureDenied,
    ServiceDisclosureDenied,
    BotDisclosureDenied,
    ToolGrantDisclosureDenied,
    DisclosureApprovalRequired,
    DisclosureApprovalMustBeSeparate,
    DisclosureApprovalInvalid,
    DisclosureVerifierUnavailable,
}

impl DisclosureDenialReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EvidenceRevoked => "evidence_revoked",
            Self::DisclosureOwnerMismatch => "disclosure_owner_mismatch",
            Self::AuthorityChanged(reason) => reason.as_str(),
            Self::RoomDisclosurePolicyDenied => "room_disclosure_policy_denied",
            Self::DelegationDisclosureDenied => "delegation_disclosure_denied",
            Self::ServiceDisclosureDenied => "service_disclosure_denied",
            Self::BotDisclosureDenied => "bot_disclosure_denied",
            Self::ToolGrantDisclosureDenied => "tool_grant_disclosure_denied",
            Self::DisclosureApprovalRequired => "disclosure_approval_required",
            Self::DisclosureApprovalMustBeSeparate => "disclosure_approval_must_be_separate",
            Self::DisclosureApprovalInvalid => "disclosure_approval_invalid",
            Self::DisclosureVerifierUnavailable => "disclosure_verifier_unavailable",
        }
    }
}

impl fmt::Display for DisclosureDenialReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Sanitized fail-closed pre-disclosure denial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisclosureDenial {
    pub reason: DisclosureDenialReason,
    pub detail_code: &'static str,
}

impl DisclosureDenial {
    pub const fn new(reason: DisclosureDenialReason) -> Self {
        Self {
            reason,
            detail_code: reason.as_str(),
        }
    }

    pub const fn with_detail(reason: DisclosureDenialReason, detail_code: &'static str) -> Self {
        Self {
            reason,
            detail_code,
        }
    }
}

impl fmt::Display for DisclosureDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "pre-disclosure check denied ({}: {})",
            self.reason.as_str(),
            self.detail_code
        )
    }
}

impl std::error::Error for DisclosureDenial {}

/// Authorized pre-disclosure decision metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDisclosure {
    pub target_audience: DisclosureAudience,
    pub disclosure_approval: Option<VerifiedApproval>,
    pub policy_revision: Revision,
}

/// Inputs for evaluating whether a completed tool result may be disclosed to a
/// specific [`DisclosureAudience`].
#[derive(Debug, Clone)]
pub struct DisclosureAuthorityCheck<'a> {
    pub run_id: &'a BotRunId,
    pub room_id: &'a RoomId,
    pub bot_id: &'a BotId,
    pub bot_version: BotVersion,
    pub initiating_user_id: &'a PrincipalId,
    pub execution_generation: ExecutionGeneration,
    pub expected_policy_revision: Revision,
    pub tool_key: &'a ToolManifestKey,
    pub required_scopes: &'a BTreeSet<ServiceScope>,
    pub service_dependencies: &'a BTreeSet<String>,
    pub canonical_args_digest: &'a CanonicalArgsDigest,
    pub target_resource_id: &'a ResourceId,
    pub effective_destination: &'a ProcessingDestination,
    pub envelope_visibility: EvidenceVisibility,
    pub envelope_revoked: bool,
    pub execution_approval_id: Option<&'a ApprovalId>,
    pub target_audience: &'a DisclosureAudience,
    pub disclosure_approval_id: Option<&'a ApprovalId>,
    pub now_epoch_ms: u64,
}

/// Evaluates the pre-disclosure recheck immediately before publishing tool
/// results into a room or returning them to a private owner.
///
/// Reading private data (`EvidenceVisibility::PrivateOwner`) with read
/// permission alone NEVER authorizes room publication: publishing private data
/// to a [`DisclosureAudience::Room`] requires explicit room-disclosure
/// authorization in delegation, room policy, bot authority, tool grant,
/// every required service binding, AND a separate single-use human disclosure
/// approval bound to `DisclosureAudience::Room(room_id)`.
pub fn evaluate_disclosure_authority(
    check: &DisclosureAuthorityCheck<'_>,
    snapshot: &AuthoritySnapshot,
    approval_verifier: &dyn ApprovalVerifier,
) -> Result<VerifiedDisclosure, DisclosureDenial> {
    if check.envelope_revoked
        || check.envelope_visibility == EvidenceVisibility::RedactedAfterRevocation
    {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::EvidenceRevoked,
        ));
    }

    let delegation = &snapshot.delegation;
    let room = &snapshot.room;
    let bot = &snapshot.bot;

    if !delegation.is_active()
        || delegation.initiating_user().id() != check.initiating_user_id
        || delegation.run_id() != check.run_id
    {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::DelegationInactive),
        ));
    }
    if delegation.room_id() != check.room_id {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::RoomMismatch),
        ));
    }
    if delegation.acting_bot_id() != check.bot_id
        || delegation.acting_bot_version() != check.bot_version
    {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::BotIdentityMismatch),
        ));
    }
    if delegation.execution_generation() != snapshot.active_run_generation
        || snapshot.active_run_generation != check.execution_generation
    {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::AuthorityChanged(
                AuthorityDenialReason::StaleExecutionGeneration,
            ),
        ));
    }
    if !bot.enabled {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::BotDisabled),
        ));
    }
    if bot.definition.bot_id() != check.bot_id || bot.definition.version() != check.bot_version {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::BotIdentityMismatch),
        ));
    }

    // Re-verify explicit tool grant and exact granted version remain intact.
    let Some(tool_grant) = snapshot.tool_grants.get(&check.tool_key.tool_id) else {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::ToolGrantMissing),
        ));
    };
    if !tool_grant
        .allowed_versions
        .contains(&check.tool_key.version)
    {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::ToolVersionNotGranted),
        ));
    }

    // Re-verify all required service bindings remain active, owned, and still
    // grant every required scope across all layers.
    let mut service_granted_scopes = BTreeSet::new();
    if !check.required_scopes.is_empty() && check.service_dependencies.is_empty() {
        return Err(DisclosureDenial::new(
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::ServiceBindingMissing),
        ));
    }
    for dep in check.service_dependencies {
        let Some(binding) = snapshot.service.get(dep) else {
            return Err(DisclosureDenial::new(
                DisclosureDenialReason::AuthorityChanged(
                    AuthorityDenialReason::ServiceBindingMissing,
                ),
            ));
        };
        if binding.revoked {
            return Err(DisclosureDenial::new(
                DisclosureDenialReason::AuthorityChanged(
                    AuthorityDenialReason::ServiceBindingRevoked,
                ),
            ));
        }
        if &binding.owner_principal_id != check.initiating_user_id {
            return Err(DisclosureDenial::new(
                DisclosureDenialReason::AuthorityChanged(
                    AuthorityDenialReason::ServiceOwnershipMismatch,
                ),
            ));
        }
        for scope in &binding.granted_scopes {
            if scope.is_supported_read_only() && !scope.is_forbidden_write_scope() {
                service_granted_scopes.insert(scope.clone());
            }
        }
    }
    for scope in check.required_scopes {
        if scope.is_forbidden_write_scope() || !scope.is_supported_read_only() {
            return Err(DisclosureDenial::new(
                DisclosureDenialReason::AuthorityChanged(
                    AuthorityDenialReason::ForbiddenOrUnsupportedScope,
                ),
            ));
        }
        if !delegation.delegated_scopes().contains(scope) {
            return Err(DisclosureDenial::new(
                DisclosureDenialReason::AuthorityChanged(
                    AuthorityDenialReason::DelegationScopeDenied,
                ),
            ));
        }
        if !service_granted_scopes.contains(scope) {
            return Err(DisclosureDenial::new(
                DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::ServiceScopeDenied),
            ));
        }
        if !room.allowed_scopes.contains(scope) {
            return Err(DisclosureDenial::new(
                DisclosureDenialReason::AuthorityChanged(
                    AuthorityDenialReason::RoomPolicyScopeDenied,
                ),
            ));
        }
        if !bot.allowed_scopes.contains(scope) {
            return Err(DisclosureDenial::new(
                DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::BotScopeDenied),
            ));
        }
        if !tool_grant.granted_scopes.contains(scope) {
            return Err(DisclosureDenial::new(
                DisclosureDenialReason::AuthorityChanged(
                    AuthorityDenialReason::ToolGrantScopeDenied,
                ),
            ));
        }
    }

    match check.target_audience {
        DisclosureAudience::PrivateOwner(target_owner) => {
            if target_owner != check.initiating_user_id {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::DisclosureOwnerMismatch,
                ));
            }
            if check.envelope_visibility == EvidenceVisibility::Room {
                if room.room.id() != check.room_id {
                    return Err(DisclosureDenial::new(
                        DisclosureDenialReason::AuthorityChanged(
                            AuthorityDenialReason::RoomMismatch,
                        ),
                    ));
                }
                if !room.status.allows_reads() {
                    return Err(DisclosureDenial::new(
                        DisclosureDenialReason::AuthorityChanged(
                            AuthorityDenialReason::RoomNotActive,
                        ),
                    ));
                }
                if !room.room.has_member(target_owner) {
                    return Err(DisclosureDenial::new(
                        DisclosureDenialReason::AuthorityChanged(
                            AuthorityDenialReason::InitiatingUserNotRoomMember,
                        ),
                    ));
                }
            }
            Ok(VerifiedDisclosure {
                target_audience: check.target_audience.clone(),
                disclosure_approval: None,
                policy_revision: room.policy_revision,
            })
        }
        DisclosureAudience::Room(target_room_id) => {
            if target_room_id != check.room_id || room.room.id() != check.room_id {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::RoomMismatch),
                ));
            }
            if room.status != RoomStatus::Active {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::RoomNotActive),
                ));
            }
            if room.policy_revision != check.expected_policy_revision {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(
                        AuthorityDenialReason::PolicyRevisionMismatch,
                    ),
                ));
            }
            if !room.room.has_member(check.initiating_user_id) {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(
                        AuthorityDenialReason::InitiatingUserNotRoomMember,
                    ),
                ));
            }
            if !room.bot_member_active
                || !room.room.has_member(delegation.acting_bot_principal().id())
            {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(
                        AuthorityDenialReason::BotNotRoomMember,
                    ),
                ));
            }
            if bot.room_grants.room_id() != room.room.id() {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::RoomMismatch),
                ));
            }
            if bot.room_grants.policy_revision() != room.policy_revision {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(
                        AuthorityDenialReason::PolicyRevisionMismatch,
                    ),
                ));
            }

            let effective_bot = bot.effective_permissions();
            if !delegation
                .delegated_tools()
                .contains(&check.tool_key.tool_id)
            {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(
                        AuthorityDenialReason::DelegationToolDenied,
                    ),
                ));
            }
            if !room.allowed_tools.contains(&check.tool_key.tool_id) {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(
                        AuthorityDenialReason::RoomPolicyToolDenied,
                    ),
                ));
            }
            if !effective_bot.can_use_tool(&check.tool_key.tool_id) {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::BotToolDenied),
                ));
            }

            if !delegation
                .delegated_capabilities()
                .contains(&BotCapability::PublishContribution)
            {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(
                        AuthorityDenialReason::DelegationCapabilityDenied,
                    ),
                ));
            }
            if !room
                .allowed_capabilities
                .contains(&BotCapability::PublishContribution)
            {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(
                        AuthorityDenialReason::RoomPolicyCapabilityDenied,
                    ),
                ));
            }
            if !effective_bot.has_effective_capability(BotCapability::PublishContribution) {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::AuthorityChanged(
                        AuthorityDenialReason::BotCapabilityDenied,
                    ),
                ));
            }

            // Room-scoped evidence may publish once live membership, policy
            // revision, tool grants, scopes and publish capability pass.
            if check.envelope_visibility == EvidenceVisibility::Room {
                return Ok(VerifiedDisclosure {
                    target_audience: check.target_audience.clone(),
                    disclosure_approval: None,
                    policy_revision: room.policy_revision,
                });
            }

            // PrivateOwner evidence requires explicit separate disclosure
            // authorization across every layer AND a distinct single-use
            // disclosure approval bound to DisclosureAudience::Room(room_id).
            if !delegation.allows_room_disclosure() {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::DelegationDisclosureDenied,
                ));
            }
            if !room.allow_private_data_disclosure {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::RoomDisclosurePolicyDenied,
                ));
            }
            if !bot.allow_room_disclosure {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::BotDisclosureDenied,
                ));
            }
            if !tool_grant.allow_room_disclosure {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::ToolGrantDisclosureDenied,
                ));
            }
            for dep in check.service_dependencies {
                let Some(binding) = snapshot.service.get(dep) else {
                    return Err(DisclosureDenial::new(
                        DisclosureDenialReason::AuthorityChanged(
                            AuthorityDenialReason::ServiceBindingMissing,
                        ),
                    ));
                };
                if !binding.allow_room_disclosure {
                    return Err(DisclosureDenial::new(
                        DisclosureDenialReason::ServiceDisclosureDenied,
                    ));
                }
            }

            let Some(disclosure_approval_id) = check.disclosure_approval_id else {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::DisclosureApprovalRequired,
                ));
            };
            if check.execution_approval_id == Some(disclosure_approval_id) {
                return Err(DisclosureDenial::new(
                    DisclosureDenialReason::DisclosureApprovalMustBeSeparate,
                ));
            }

            let disclosure_invocation = ApprovalInvocation {
                run_id: check.run_id.clone(),
                tool_id: check.tool_key.tool_id.clone(),
                tool_version: check.tool_key.version.clone(),
                canonical_args_digest: check.canonical_args_digest.clone(),
                target: check.target_resource_id.clone(),
                acting_principal: check.initiating_user_id.clone(),
                disclosure_audience: DisclosureAudience::Room(target_room_id.clone()),
                destination: check.effective_destination.clone(),
                invoked_at_epoch_ms: check.now_epoch_ms,
                policy_revision: room.policy_revision,
            };

            let map_disclosure_approval_err = |err: ApprovalVerificationError| match err {
                ApprovalVerificationError::VerifierUnavailable { .. } => {
                    DisclosureDenial::with_detail(
                        DisclosureDenialReason::DisclosureVerifierUnavailable,
                        err.reason_code(),
                    )
                }
                other => DisclosureDenial::with_detail(
                    DisclosureDenialReason::DisclosureApprovalInvalid,
                    other.reason_code(),
                ),
            };

            // Preview non-destructively first so explicit scope restrictions
            // that omit required scopes fail closed without burning the
            // single-use disclosure approval.
            let preview = approval_verifier
                .verify_approval(
                    disclosure_approval_id,
                    &disclosure_invocation,
                    check.initiating_user_id,
                )
                .map_err(map_disclosure_approval_err)?;
            if let Some(approval_scopes) = &preview.granted_scopes {
                if !check.required_scopes.is_subset(approval_scopes) {
                    return Err(DisclosureDenial::new(
                        DisclosureDenialReason::AuthorityChanged(
                            AuthorityDenialReason::ApprovalScopeDenied,
                        ),
                    ));
                }
            }

            let verified = approval_verifier
                .verify_and_consume_approval(
                    disclosure_approval_id,
                    &disclosure_invocation,
                    check.initiating_user_id,
                )
                .map_err(map_disclosure_approval_err)?;
            if let Some(approval_scopes) = &verified.granted_scopes {
                if !check.required_scopes.is_subset(approval_scopes) {
                    return Err(DisclosureDenial::new(
                        DisclosureDenialReason::AuthorityChanged(
                            AuthorityDenialReason::ApprovalScopeDenied,
                        ),
                    ));
                }
            }

            Ok(VerifiedDisclosure {
                target_audience: check.target_audience.clone(),
                disclosure_approval: Some(verified),
                policy_revision: room.policy_revision,
            })
        }
    }
}
