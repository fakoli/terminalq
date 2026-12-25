//! Invocation-bound approvals enforcing single-use allowance (`max_uses = 1`),
//! exact tool/argument/target/principal/audience/destination/expiry/policy
//! binding and strict refusal of bot self-approval.

use crate::bot::{ProcessingDestination, ToolId, ToolVersion};
use crate::bot_run::BotRunId;
use crate::identity::{Principal, PrincipalId, PrincipalKind};
use crate::ids::Revision;
use crate::room::{ResourceId, RoomId};
use crate::validate_lowercase_identifier;
use std::fmt;

/// Single-use approval allowance enforced in v1 (no standing approvals).
pub const SINGLE_USE_MAX_USES: u32 = 1;

const SHA256_HEX_LEN: usize = 64;

/// Stable identifier of an approval request.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ApprovalId(String);

/// Error returned when an approval identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidApprovalId;

impl fmt::Display for InvalidApprovalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("approval identifiers must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -")
    }
}

impl std::error::Error for InvalidApprovalId {}

impl ApprovalId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidApprovalId> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidApprovalId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ApprovalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lowercase 64-character SHA-256 hex digest of canonicalized tool arguments.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CanonicalArgsDigest(String);

/// Error returned when a canonical arguments digest is not a 64-char lowercase hex SHA-256 string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidCanonicalArgsDigest;

impl fmt::Display for InvalidCanonicalArgsDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("canonical arguments digest must be a 64-character lowercase hexadecimal SHA-256 digest")
    }
}

impl std::error::Error for InvalidCanonicalArgsDigest {}

impl CanonicalArgsDigest {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidCanonicalArgsDigest> {
        let value = value.as_ref();
        if value.len() != SHA256_HEX_LEN {
            return Err(InvalidCanonicalArgsDigest);
        }
        if !value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(InvalidCanonicalArgsDigest);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CanonicalArgsDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Audience authorized to receive the result of an approved invocation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DisclosureAudience {
    /// Result stays private to the specified human owner.
    PrivateOwner(PrincipalId),
    /// Result may be disclosed to members of the specified room.
    Room(RoomId),
}

/// Exact immutable binding attached to a single-use [`ApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalBinding {
    tool_id: ToolId,
    tool_version: ToolVersion,
    canonical_args_digest: CanonicalArgsDigest,
    target: ResourceId,
    acting_principal: PrincipalId,
    disclosure_audience: DisclosureAudience,
    destination: ProcessingDestination,
    expires_at_epoch_ms: u64,
    policy_revision: Revision,
    max_uses: u32,
}

/// Specification input for constructing a validated [`ApprovalBinding`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalBindingSpec {
    pub tool_id: ToolId,
    pub tool_version: ToolVersion,
    pub canonical_args_digest: CanonicalArgsDigest,
    pub target: ResourceId,
    pub acting_principal: PrincipalId,
    pub disclosure_audience: DisclosureAudience,
    pub destination: ProcessingDestination,
    pub expires_at_epoch_ms: u64,
    pub policy_revision: Revision,
    pub max_uses: u32,
}

impl ApprovalBinding {
    /// Constructs a strictly single-use invocation binding (`max_uses == 1`).
    pub fn new(spec: ApprovalBindingSpec) -> Result<Self, ApprovalError> {
        if spec.max_uses != SINGLE_USE_MAX_USES {
            return Err(ApprovalError::StandingApprovalForbidden {
                requested_max_uses: spec.max_uses,
            });
        }
        if spec.expires_at_epoch_ms == 0 || spec.expires_at_epoch_ms > i64::MAX as u64 {
            return Err(ApprovalError::InvalidExpiry);
        }
        if !spec.destination.has_valid_identifiers() {
            return Err(ApprovalError::InvalidDestination);
        }
        Ok(Self {
            tool_id: spec.tool_id,
            tool_version: spec.tool_version,
            canonical_args_digest: spec.canonical_args_digest,
            target: spec.target,
            acting_principal: spec.acting_principal,
            disclosure_audience: spec.disclosure_audience,
            destination: spec.destination,
            expires_at_epoch_ms: spec.expires_at_epoch_ms,
            policy_revision: spec.policy_revision,
            max_uses: spec.max_uses,
        })
    }

    pub fn tool_id(&self) -> &ToolId {
        &self.tool_id
    }

    pub fn tool_version(&self) -> &ToolVersion {
        &self.tool_version
    }

    pub fn canonical_args_digest(&self) -> &CanonicalArgsDigest {
        &self.canonical_args_digest
    }

    pub fn target(&self) -> &ResourceId {
        &self.target
    }

    pub fn acting_principal(&self) -> &PrincipalId {
        &self.acting_principal
    }

    pub fn disclosure_audience(&self) -> &DisclosureAudience {
        &self.disclosure_audience
    }

    pub fn destination(&self) -> &ProcessingDestination {
        &self.destination
    }

    pub const fn expires_at_epoch_ms(&self) -> u64 {
        self.expires_at_epoch_ms
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }

    pub const fn max_uses(&self) -> u32 {
        self.max_uses
    }
}

/// Human decision outcome on an [`ApprovalRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalDecisionKind {
    Approve,
    Deny,
}

/// Recorded human decision attached to an [`ApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalDecision {
    authorizer: PrincipalId,
    kind: ApprovalDecisionKind,
    decided_at_epoch_ms: u64,
    policy_revision: Revision,
}

impl ApprovalDecision {
    /// Creates a decision only for a human authorizer; bot principals fail closed.
    pub fn new(
        authorizer: &Principal,
        kind: ApprovalDecisionKind,
        decided_at_epoch_ms: u64,
        policy_revision: Revision,
    ) -> Result<Self, ApprovalError> {
        if authorizer.kind() != PrincipalKind::Human {
            return Err(ApprovalError::BotSelfApprovalForbidden {
                principal: authorizer.id().clone(),
            });
        }
        if decided_at_epoch_ms > i64::MAX as u64 {
            return Err(ApprovalError::InvalidTimestamp);
        }
        Ok(Self {
            authorizer: authorizer.id().clone(),
            kind,
            decided_at_epoch_ms,
            policy_revision,
        })
    }

    pub fn authorizer(&self) -> &PrincipalId {
        &self.authorizer
    }

    pub const fn kind(&self) -> ApprovalDecisionKind {
        self.kind
    }

    pub const fn decided_at_epoch_ms(&self) -> u64 {
        self.decided_at_epoch_ms
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }
}

/// Concrete tool invocation context validated against an approved [`ApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalInvocation {
    pub run_id: BotRunId,
    pub tool_id: ToolId,
    pub tool_version: ToolVersion,
    pub canonical_args_digest: CanonicalArgsDigest,
    pub target: ResourceId,
    pub acting_principal: PrincipalId,
    pub disclosure_audience: DisclosureAudience,
    pub destination: ProcessingDestination,
    pub invoked_at_epoch_ms: u64,
    pub policy_revision: Revision,
}

/// Lifecycle status of an [`ApprovalRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
    Cancelled,
    Expired,
    Consumed,
}

impl ApprovalStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Consumed => "consumed",
        }
    }
}

impl fmt::Display for ApprovalStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Errors returned when validating or redeeming an [`ApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalError {
    StandingApprovalForbidden {
        requested_max_uses: u32,
    },
    InvalidExpiry,
    InvalidTimestamp,
    InvalidDestination,
    AlreadyExpiredAtCreation {
        created_at_epoch_ms: u64,
        expires_at_epoch_ms: u64,
    },
    BotSelfApprovalForbidden {
        principal: PrincipalId,
    },
    NotPending {
        status: ApprovalStatus,
    },
    NotApproved {
        status: ApprovalStatus,
    },
    CannotCancelInState {
        status: ApprovalStatus,
    },
    AllowanceExhausted {
        max_uses: u32,
        uses_consumed: u32,
    },
    Expired {
        now_epoch_ms: u64,
        expires_at_epoch_ms: u64,
    },
    RunIdMismatch {
        expected: BotRunId,
        actual: BotRunId,
    },
    ToolIdMismatch {
        expected: ToolId,
        actual: ToolId,
    },
    ToolVersionMismatch {
        expected: ToolVersion,
        actual: ToolVersion,
    },
    CanonicalArgsDigestMismatch {
        expected: CanonicalArgsDigest,
        actual: CanonicalArgsDigest,
    },
    TargetMismatch {
        expected: ResourceId,
        actual: ResourceId,
    },
    ActingPrincipalMismatch {
        expected: PrincipalId,
        actual: PrincipalId,
    },
    DisclosureAudienceMismatch {
        expected: DisclosureAudience,
        actual: DisclosureAudience,
    },
    DestinationMismatch {
        expected: ProcessingDestination,
        actual: ProcessingDestination,
    },
    PolicyRevisionMismatch {
        expected: Revision,
        actual: Revision,
    },
}

impl fmt::Display for ApprovalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StandingApprovalForbidden { requested_max_uses } => write!(
                f,
                "standing approvals are forbidden in v1: max_uses must be {SINGLE_USE_MAX_USES}, got {requested_max_uses}"
            ),
            Self::InvalidExpiry => {
                f.write_str("approval expiry timestamp must be positive and SQLite-compatible")
            }
            Self::InvalidTimestamp => {
                f.write_str("approval timestamp must fit a non-negative SQLite integer")
            }
            Self::InvalidDestination => {
                f.write_str("approval destination identifier must not be blank")
            }
            Self::AlreadyExpiredAtCreation {
                created_at_epoch_ms,
                expires_at_epoch_ms,
            } => write!(
                f,
                "approval request created at {created_at_epoch_ms} is already expired (expires_at={expires_at_epoch_ms})"
            ),
            Self::BotSelfApprovalForbidden { principal } => {
                write!(
                    f,
                    "bot principal {principal} cannot decide or self-approve an approval request"
                )
            }
            Self::NotPending { status } => {
                write!(
                    f,
                    "approval request is not pending (current status: {status})"
                )
            }
            Self::NotApproved { status } => {
                write!(
                    f,
                    "approval request is not approved (current status: {status})"
                )
            }
            Self::CannotCancelInState { status } => {
                write!(f, "cannot cancel approval request in status {status}")
            }
            Self::AllowanceExhausted {
                max_uses,
                uses_consumed,
            } => write!(
                f,
                "single-use approval allowance exhausted ({uses_consumed}/{max_uses} used)"
            ),
            Self::Expired {
                now_epoch_ms,
                expires_at_epoch_ms,
            } => write!(
                f,
                "approval expired at {expires_at_epoch_ms} (checked at {now_epoch_ms})"
            ),
            Self::RunIdMismatch { expected, actual } => {
                write!(
                    f,
                    "approval run id mismatch: expected {expected}, got {actual}"
                )
            }
            Self::ToolIdMismatch { expected, actual } => {
                write!(
                    f,
                    "approval tool id mismatch: expected {expected}, got {actual}"
                )
            }
            Self::ToolVersionMismatch { expected, actual } => {
                write!(
                    f,
                    "approval tool version mismatch: expected {expected}, got {actual}"
                )
            }
            Self::CanonicalArgsDigestMismatch { expected, actual } => write!(
                f,
                "approval canonical arguments digest mismatch: expected {expected}, got {actual}"
            ),
            Self::TargetMismatch { expected, actual } => {
                write!(
                    f,
                    "approval target mismatch: expected {expected}, got {actual}"
                )
            }
            Self::ActingPrincipalMismatch { expected, actual } => write!(
                f,
                "approval acting principal mismatch: expected {expected}, got {actual}"
            ),
            Self::DisclosureAudienceMismatch { .. } => {
                f.write_str("approval disclosure audience does not match invocation")
            }
            Self::DestinationMismatch { .. } => {
                f.write_str("approval destination does not match invocation")
            }
            Self::PolicyRevisionMismatch { expected, actual } => write!(
                f,
                "approval policy revision mismatch: expected {expected}, got {actual}"
            ),
        }
    }
}

impl std::error::Error for ApprovalError {}

/// Single-use, invocation-bound approval request linked to a [`BotRunId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    id: ApprovalId,
    run_id: BotRunId,
    binding: ApprovalBinding,
    status: ApprovalStatus,
    uses_consumed: u32,
    decision: Option<ApprovalDecision>,
}

impl ApprovalRequest {
    /// Creates a pending approval request that has not yet expired.
    pub fn new(
        id: ApprovalId,
        run_id: BotRunId,
        binding: ApprovalBinding,
        created_at_epoch_ms: u64,
    ) -> Result<Self, ApprovalError> {
        if created_at_epoch_ms > i64::MAX as u64 {
            return Err(ApprovalError::InvalidTimestamp);
        }
        if created_at_epoch_ms >= binding.expires_at_epoch_ms() {
            return Err(ApprovalError::AlreadyExpiredAtCreation {
                created_at_epoch_ms,
                expires_at_epoch_ms: binding.expires_at_epoch_ms(),
            });
        }
        Ok(Self {
            id,
            run_id,
            binding,
            status: ApprovalStatus::Pending,
            uses_consumed: 0,
            decision: None,
        })
    }

    /// Applies a human approval or denial decision, failing closed for bot
    /// principals, non-pending requests, expired requests, or stale policy revisions.
    pub fn apply_decision(
        &mut self,
        authorizer: &Principal,
        kind: ApprovalDecisionKind,
        decided_at_epoch_ms: u64,
        active_policy_revision: Revision,
    ) -> Result<(), ApprovalError> {
        let decision = ApprovalDecision::new(
            authorizer,
            kind,
            decided_at_epoch_ms,
            active_policy_revision,
        )?;
        if self.status != ApprovalStatus::Pending {
            return Err(ApprovalError::NotPending {
                status: self.status,
            });
        }
        if decided_at_epoch_ms >= self.binding.expires_at_epoch_ms() {
            return Err(ApprovalError::Expired {
                now_epoch_ms: decided_at_epoch_ms,
                expires_at_epoch_ms: self.binding.expires_at_epoch_ms(),
            });
        }
        if active_policy_revision != self.binding.policy_revision() {
            return Err(ApprovalError::PolicyRevisionMismatch {
                expected: self.binding.policy_revision(),
                actual: active_policy_revision,
            });
        }
        self.status = match kind {
            ApprovalDecisionKind::Approve => ApprovalStatus::Approved,
            ApprovalDecisionKind::Deny => ApprovalStatus::Denied,
        };
        self.decision = Some(decision);
        Ok(())
    }

    /// Transitions a pending or unused approved request to `Expired` if `now_epoch_ms`
    /// has reached or passed its expiry timestamp.
    pub fn expire_if_due(&mut self, now_epoch_ms: u64) -> bool {
        if matches!(
            self.status,
            ApprovalStatus::Pending | ApprovalStatus::Approved
        ) && now_epoch_ms >= self.binding.expires_at_epoch_ms()
        {
            self.status = ApprovalStatus::Expired;
            return true;
        }
        false
    }

    /// Cancels a pending or unused approved request (used during cancellation propagation).
    pub fn cancel(&mut self) -> Result<(), ApprovalError> {
        if !matches!(
            self.status,
            ApprovalStatus::Pending | ApprovalStatus::Approved
        ) {
            return Err(ApprovalError::CannotCancelInState {
                status: self.status,
            });
        }
        self.status = ApprovalStatus::Cancelled;
        Ok(())
    }

    /// Read-only check verifying that `invocation` matches every bound field and
    /// that the approval is approved, unexpired, and unconsumed.
    pub fn validate_invocation(
        &self,
        invocation: &ApprovalInvocation,
    ) -> Result<(), ApprovalError> {
        if self.status == ApprovalStatus::Consumed || self.uses_consumed >= self.binding.max_uses()
        {
            return Err(ApprovalError::AllowanceExhausted {
                max_uses: self.binding.max_uses(),
                uses_consumed: self.uses_consumed,
            });
        }
        if self.status != ApprovalStatus::Approved {
            return Err(ApprovalError::NotApproved {
                status: self.status,
            });
        }
        if !matches!(
            self.decision.as_ref().map(ApprovalDecision::kind),
            Some(ApprovalDecisionKind::Approve)
        ) {
            return Err(ApprovalError::NotApproved {
                status: self.status,
            });
        }
        if invocation.invoked_at_epoch_ms >= self.binding.expires_at_epoch_ms() {
            return Err(ApprovalError::Expired {
                now_epoch_ms: invocation.invoked_at_epoch_ms,
                expires_at_epoch_ms: self.binding.expires_at_epoch_ms(),
            });
        }
        if invocation.run_id != self.run_id {
            return Err(ApprovalError::RunIdMismatch {
                expected: self.run_id.clone(),
                actual: invocation.run_id.clone(),
            });
        }
        if &invocation.tool_id != self.binding.tool_id() {
            return Err(ApprovalError::ToolIdMismatch {
                expected: self.binding.tool_id().clone(),
                actual: invocation.tool_id.clone(),
            });
        }
        if &invocation.tool_version != self.binding.tool_version() {
            return Err(ApprovalError::ToolVersionMismatch {
                expected: self.binding.tool_version().clone(),
                actual: invocation.tool_version.clone(),
            });
        }
        if &invocation.canonical_args_digest != self.binding.canonical_args_digest() {
            return Err(ApprovalError::CanonicalArgsDigestMismatch {
                expected: self.binding.canonical_args_digest().clone(),
                actual: invocation.canonical_args_digest.clone(),
            });
        }
        if &invocation.target != self.binding.target() {
            return Err(ApprovalError::TargetMismatch {
                expected: self.binding.target().clone(),
                actual: invocation.target.clone(),
            });
        }
        if &invocation.acting_principal != self.binding.acting_principal() {
            return Err(ApprovalError::ActingPrincipalMismatch {
                expected: self.binding.acting_principal().clone(),
                actual: invocation.acting_principal.clone(),
            });
        }
        if &invocation.disclosure_audience != self.binding.disclosure_audience() {
            return Err(ApprovalError::DisclosureAudienceMismatch {
                expected: self.binding.disclosure_audience().clone(),
                actual: invocation.disclosure_audience.clone(),
            });
        }
        if &invocation.destination != self.binding.destination() {
            return Err(ApprovalError::DestinationMismatch {
                expected: self.binding.destination().clone(),
                actual: invocation.destination.clone(),
            });
        }
        if invocation.policy_revision != self.binding.policy_revision() {
            return Err(ApprovalError::PolicyRevisionMismatch {
                expected: self.binding.policy_revision(),
                actual: invocation.policy_revision,
            });
        }
        Ok(())
    }

    /// Validates `invocation` against the exact binding and atomically consumes
    /// the single-use allowance (`max_uses = 1`).
    pub fn validate_and_consume(
        &mut self,
        invocation: &ApprovalInvocation,
    ) -> Result<(), ApprovalError> {
        self.validate_invocation(invocation)?;
        self.uses_consumed += 1;
        self.status = ApprovalStatus::Consumed;
        Ok(())
    }

    pub fn id(&self) -> &ApprovalId {
        &self.id
    }

    pub fn run_id(&self) -> &BotRunId {
        &self.run_id
    }

    pub fn binding(&self) -> &ApprovalBinding {
        &self.binding
    }

    pub const fn status(&self) -> ApprovalStatus {
        self.status
    }

    pub const fn uses_consumed(&self) -> u32 {
        self.uses_consumed
    }

    pub fn decision(&self) -> Option<&ApprovalDecision> {
        self.decision.as_ref()
    }
}
