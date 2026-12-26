//! Monotonic policy-epoch revocation propagation (`RevocationBus`), pending
//! disclosure invalidation, and pre-execution / pre-delivery / pre-persistence
//! reauthorization gates (PRD R006, R007, D008).
//!
//! Guarantees:
//! - Revoking a service binding, disconnecting an account, removing a room
//!   member, expiring/revoking a grant, revoking a principal, or advancing a
//!   principal's `policy_version` monotonically advances `revocation_epoch` and
//!   synchronously invalidates dependent grants, pending disclosures and
//!   attached [`crate::auth_cache::AuthPartitionedCache`] entries within `<= 1s`
//!   so the very next call is blocked.
//! - Queued work reauthorizes at [`ReauthorizationStage::PreExecution`];
//!   in-flight work reauthorizes at [`ReauthorizationStage::PreDelivery`] and
//!   [`ReauthorizationStage::PrePersistence`] before emitting or storing
//!   results.
//! - During a bot handoff ([`execute_bot_handoff`]), an expired or revoked
//!   authorization blocks only the affected operation (and operations explicitly
//!   depending on it) without discarding unrelated permitted work.
//! - All identifiers, errors, receipts and events are redacted and secret-free.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::policy::{ServiceScope, contains_sensitive_marker};
use terminalq_domain::room::RoomId;
use tokio::sync::broadcast;

/// Maximum revocation propagation latency required by PRD R007 / D008 (`<= 1s`).
pub const MAX_REVOCATION_PROPAGATION_WINDOW: Duration = Duration::from_secs(1);

/// Maximum ASCII byte length of validated runtime identifiers.
pub const MAX_IDENTIFIER_LEN: usize = 128;

/// Required byte length of a lowercase hexadecimal SHA-256 digest.
const SHA256_HEX_LEN: usize = 64;

/// Default broadcast channel capacity for async revocation subscribers.
const REVOCATION_BROADCAST_CAPACITY: usize = 256;

/// Validated opaque account reference matching OpenAPI
/// `ServiceBinding.account_ref`: `^[a-z0-9][a-z0-9_.:-]{0,127}$`.
///
/// Never carries raw account numbers, credentials or traversal segments.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct AccountRef(String);

impl AccountRef {
    /// Parses and validates an opaque `account_ref`.
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, RevocationError> {
        let value = raw.as_ref().trim();
        if value.is_empty() || value.len() > MAX_IDENTIFIER_LEN {
            return Err(RevocationError::InvalidAccountRef {
                reason: "account_ref must be 1..=128 ASCII characters",
            });
        }
        let bytes = value.as_bytes();
        let Some((&first, rest)) = bytes.split_first() else {
            return Err(RevocationError::InvalidAccountRef {
                reason: "account_ref must not be empty",
            });
        };
        if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
            return Err(RevocationError::InvalidAccountRef {
                reason: "account_ref must match ^[a-z0-9][a-z0-9_.:-]{0,127}$",
            });
        }
        if !rest.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-')
        }) {
            return Err(RevocationError::InvalidAccountRef {
                reason: "account_ref must match ^[a-z0-9][a-z0-9_.:-]{0,127}$",
            });
        }
        if value.contains("..") {
            return Err(RevocationError::InvalidAccountRef {
                reason: "account_ref must not contain '..'",
            });
        }
        if contains_sensitive_marker(value) {
            return Err(RevocationError::InvalidAccountRef {
                reason: "account_ref must not contain credential-shaped markers",
            });
        }
        Ok(Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for AccountRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Confirmed audience scope for a disclosure proposal (`contracts/openapi.yaml`
/// `DisclosureAudienceScope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisclosureAudienceScope {
    OwnerOnly,
    RoomMembers,
    RoomAllParticipants,
}

impl DisclosureAudienceScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnerOnly => "owner_only",
            Self::RoomMembers => "room_members",
            Self::RoomAllParticipants => "room_all_participants",
        }
    }

    /// True when the audience includes room participants beyond the owner alone.
    pub const fn includes_room_audience(self) -> bool {
        matches!(self, Self::RoomMembers | Self::RoomAllParticipants)
    }
}

impl fmt::Display for DisclosureAudienceScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle state of a tracked [`AuthorizationGrant`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GrantStatus {
    Active,
    Revoked {
        epoch: u64,
        reason: RevocationReason,
    },
    Expired {
        epoch: u64,
    },
}

/// Lifecycle state of a tracked [`PendingDisclosure`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DisclosureStatus {
    Pending,
    Approved {
        authorizer_principal_id: String,
        approved_at: DateTime<Utc>,
        approved_epoch: u64,
    },
    Consumed {
        consumed_at: DateTime<Utc>,
        consumed_epoch: u64,
    },
    Expired {
        epoch: u64,
    },
    Invalidated {
        epoch: u64,
        reason: RevocationReason,
    },
}

/// Checkpoint at which queued or in-flight work is reauthorized (PRD R007).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReauthorizationStage {
    PreExecution,
    PreDelivery,
    PrePersistence,
}

impl ReauthorizationStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreExecution => "pre_execution",
            Self::PreDelivery => "pre_delivery",
            Self::PrePersistence => "pre_persistence",
        }
    }
}

impl fmt::Display for ReauthorizationStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Machine-readable revocation or reauthorization denial reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum RevocationReason {
    ServiceBindingRevoked {
        binding_id: String,
        epoch: u64,
    },
    AccountDisconnected {
        owner_principal_id: String,
        account_ref: AccountRef,
        epoch: u64,
    },
    RoomMemberRemoved {
        room_id: String,
        principal_id: String,
        epoch: u64,
    },
    GrantExpired {
        grant_id: String,
        expires_at: DateTime<Utc>,
        epoch: u64,
    },
    GrantRevoked {
        grant_id: String,
        epoch: u64,
    },
    GrantNotFound {
        grant_id: String,
    },
    GrantContextMismatch {
        grant_id: String,
        field: String,
    },
    ScopeNotGranted {
        grant_id: String,
    },
    PrincipalRevoked {
        principal_id: String,
        epoch: u64,
    },
    PolicyVersionSuperseded {
        principal_id: String,
        policy_version: u64,
        min_active_policy_version: u64,
        epoch: u64,
    },
    StaleAuthorizationEpoch {
        observed_epoch: u64,
        revoked_at_epoch: u64,
    },
    DisclosureNotFound {
        disclosure_id: String,
    },
    DisclosureNotApproved {
        disclosure_id: String,
    },
    DisclosureInvalidated {
        disclosure_id: String,
        epoch: u64,
    },
    DisclosureExpired {
        disclosure_id: String,
        expires_at: DateTime<Utc>,
    },
    DisclosureContentChanged {
        disclosure_id: String,
    },
    DisclosureAudienceChanged {
        disclosure_id: String,
    },
    DisclosureOwnerMismatch {
        disclosure_id: String,
    },
    InvalidIdentifier {
        field: String,
    },
    InvalidPolicyVersion,
    UnsupportedOrForbiddenScope,
}

/// Monotonic revocation event emitted on [`RevocationBus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RevocationEvent {
    ServiceBindingRevoked {
        binding_id: String,
        owner_principal_id: Option<String>,
        account_ref: Option<AccountRef>,
        epoch: u64,
        revoked_at: DateTime<Utc>,
    },
    AccountDisconnected {
        owner_principal_id: String,
        account_ref: AccountRef,
        affected_binding_ids: Vec<String>,
        epoch: u64,
        disconnected_at: DateTime<Utc>,
    },
    RoomMemberRemoved {
        room_id: String,
        principal_id: String,
        epoch: u64,
        removed_at: DateTime<Utc>,
    },
    GrantExpired {
        grant_id: String,
        owner_principal_id: String,
        epoch: u64,
        expired_at: DateTime<Utc>,
    },
    GrantRevoked {
        grant_id: String,
        owner_principal_id: String,
        epoch: u64,
        revoked_at: DateTime<Utc>,
    },
    PrincipalRevoked {
        principal_id: String,
        epoch: u64,
        revoked_at: DateTime<Utc>,
    },
    PolicyVersionAdvanced {
        principal_id: String,
        min_policy_version: u64,
        epoch: u64,
        updated_at: DateTime<Utc>,
    },
}

impl RevocationEvent {
    pub const fn epoch(&self) -> u64 {
        match self {
            Self::ServiceBindingRevoked { epoch, .. }
            | Self::AccountDisconnected { epoch, .. }
            | Self::RoomMemberRemoved { epoch, .. }
            | Self::GrantExpired { epoch, .. }
            | Self::GrantRevoked { epoch, .. }
            | Self::PrincipalRevoked { epoch, .. }
            | Self::PolicyVersionAdvanced { epoch, .. } => *epoch,
        }
    }
}

/// Receipt returned by every mutating revocation action on [`RevocationBus`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationReceipt {
    pub event: RevocationEvent,
    pub revocation_epoch: u64,
    pub policy_version: u64,
    pub invalidated_grant_ids: Vec<String>,
    pub invalidated_disclosure_ids: Vec<String>,
    pub invalidated_cache_entries: usize,
    pub propagation_latency: Duration,
}

impl RevocationReceipt {
    /// True when propagation completed within the PRD `<= 1s` target.
    pub fn within_propagation_sla(&self) -> bool {
        self.propagation_latency <= MAX_REVOCATION_PROPAGATION_WINDOW
    }
}

/// Errors returned by [`RevocationBus`] registration and mutation methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevocationError {
    InvalidIdentifier {
        field: &'static str,
        reason: &'static str,
    },
    InvalidAccountRef {
        reason: &'static str,
    },
    InvalidContentDigest,
    InvalidPolicyVersion,
    PolicyVersionRegression {
        current: u64,
        requested: u64,
    },
    InvalidExpiry {
        reason: &'static str,
    },
    EmptyOrUnsupportedScopes,
    DuplicateIdentifier {
        field: &'static str,
        id: String,
    },
    NotFound {
        field: &'static str,
        id: String,
    },
    AlreadyRevoked(RevocationReason),
    BotSelfApprovalForbidden,
    UnauthorizedApprover,
    DisclosureNotPending {
        disclosure_id: String,
    },
    EpochOverflow,
}

impl fmt::Display for RevocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentifier { field, reason } => {
                write!(f, "invalid {field}: {reason}")
            }
            Self::InvalidAccountRef { reason } => {
                write!(f, "invalid account_ref: {reason}")
            }
            Self::InvalidContentDigest => {
                f.write_str("content_sha256 must be a 64-character lowercase hexadecimal digest")
            }
            Self::InvalidPolicyVersion => f.write_str("policy_version must be >= 1"),
            Self::PolicyVersionRegression { current, requested } => write!(
                f,
                "policy_version must strictly advance: current {current}, requested {requested}"
            ),
            Self::InvalidExpiry { reason } => write!(f, "invalid expiry: {reason}"),
            Self::EmptyOrUnsupportedScopes => {
                f.write_str("grants must declare at least one supported v1 read-only service scope")
            }
            Self::DuplicateIdentifier { field, id } => {
                write!(f, "duplicate {field} identifier: {id}")
            }
            Self::NotFound { field, id } => write!(f, "{field} not found: {id}"),
            Self::AlreadyRevoked(reason) => {
                write!(f, "target is already revoked or invalid: {reason:?}")
            }
            Self::BotSelfApprovalForbidden => {
                f.write_str("bot principals cannot approve disclosure proposals")
            }
            Self::UnauthorizedApprover => {
                f.write_str("only the owning human principal may approve a disclosure")
            }
            Self::DisclosureNotPending { disclosure_id } => {
                write!(f, "disclosure {disclosure_id} is not pending")
            }
            Self::EpochOverflow => f.write_str("revocation epoch counter overflowed"),
        }
    }
}

impl std::error::Error for RevocationError {}

/// Proof emitted when a [`ReauthorizationStage`] gate succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReauthorizationProof {
    pub operation_id: String,
    pub stage: ReauthorizationStage,
    pub checked_epoch: u64,
    pub policy_version: u64,
    pub checked_at: DateTime<Utc>,
}

/// Fail-closed denial returned when a [`ReauthorizationStage`] gate rejects
/// queued or in-flight work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReauthorizationDenied {
    pub operation_id: String,
    pub stage: ReauthorizationStage,
    pub reason: RevocationReason,
    pub current_epoch: u64,
    pub checked_at: DateTime<Utc>,
}

impl fmt::Display for ReauthorizationDenied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "reauthorization denied for operation {} at {} (epoch {}): {:?}",
            self.operation_id,
            self.stage.as_str(),
            self.current_epoch,
            self.reason
        )
    }
}

impl std::error::Error for ReauthorizationDenied {}

/// Registration metadata linking a `ServiceBinding` to its owner and
/// `account_ref` so account disconnection cascades deterministically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceBindingRegistration {
    pub binding_id: String,
    pub owner_principal_id: PrincipalId,
    pub account_ref: AccountRef,
    pub policy_version: u64,
}

#[derive(Debug, Clone)]
struct TrackedServiceBinding {
    owner_principal_id: PrincipalId,
    account_ref: AccountRef,
    policy_version: u64,
}

/// Input specification for registering a bounded [`AuthorizationGrant`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationGrantSpec {
    pub grant_id: String,
    pub owner_principal_id: PrincipalId,
    pub acting_bot_id: Option<BotId>,
    pub room_id: Option<RoomId>,
    pub binding_id: Option<String>,
    pub account_ref: AccountRef,
    pub scopes: BTreeSet<ServiceScope>,
    pub policy_version: u64,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Tracked authorization grant managed by [`RevocationBus`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationGrant {
    pub grant_id: String,
    pub owner_principal_id: PrincipalId,
    pub acting_bot_id: Option<BotId>,
    pub room_id: Option<RoomId>,
    pub binding_id: Option<String>,
    pub account_ref: AccountRef,
    pub scopes: BTreeSet<ServiceScope>,
    pub policy_version: u64,
    pub issued_epoch: u64,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub status: GrantStatus,
}

/// Input specification for registering a content- and audience-bound pending
/// disclosure proposal (R006 / R007).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDisclosureSpec {
    pub disclosure_id: String,
    pub owner_principal_id: PrincipalId,
    pub requester_bot_id: BotId,
    pub destination_room_id: RoomId,
    pub source_binding_id: Option<String>,
    pub account_ref: Option<AccountRef>,
    pub source_grant_id: Option<String>,
    pub audience_scope: DisclosureAudienceScope,
    pub content_sha256: String,
    pub policy_version: u64,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Tracked disclosure proposal managed by [`RevocationBus`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDisclosure {
    pub disclosure_id: String,
    pub owner_principal_id: PrincipalId,
    pub requester_bot_id: BotId,
    pub destination_room_id: RoomId,
    pub source_binding_id: Option<String>,
    pub account_ref: Option<AccountRef>,
    pub source_grant_id: Option<String>,
    pub audience_scope: DisclosureAudienceScope,
    pub content_sha256: String,
    pub policy_version: u64,
    pub issued_epoch: u64,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub status: DisclosureStatus,
}

/// Authorization parameters checked at [`ReauthorizationStage::PreExecution`],
/// [`ReauthorizationStage::PreDelivery`] and
/// [`ReauthorizationStage::PrePersistence`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkAuthorization {
    pub operation_id: String,
    pub owner_principal_id: PrincipalId,
    pub acting_bot_id: Option<BotId>,
    pub room_id: Option<RoomId>,
    pub binding_id: Option<String>,
    pub account_ref: Option<AccountRef>,
    pub grant_id: Option<String>,
    pub required_scopes: BTreeSet<ServiceScope>,
    pub disclosure_id: Option<String>,
    pub expected_content_sha256: Option<String>,
    pub expected_audience_scope: Option<DisclosureAudienceScope>,
    pub policy_version: u64,
    pub enqueued_epoch: u64,
}

/// Ticket for queued work before execution begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedWorkTicket {
    authorization: WorkAuthorization,
}

impl QueuedWorkTicket {
    pub fn authorization(&self) -> &WorkAuthorization {
        &self.authorization
    }

    /// Runs the [`ReauthorizationStage::PreExecution`] gate right before queued
    /// work starts. Only authorized work transitions to [`InFlightWorkGuard`].
    pub fn begin_execution(
        self,
        bus: &RevocationBus,
        now: DateTime<Utc>,
    ) -> Result<(InFlightWorkGuard, ReauthorizationProof), ReauthorizationDenied> {
        let proof = bus.reauthorize_pre_execution(&self.authorization, now)?;
        Ok((
            InFlightWorkGuard {
                authorization: self.authorization,
                started_epoch: proof.checked_epoch,
            },
            proof,
        ))
    }
}

/// Guard for in-flight work that must reauthorize before delivery or persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlightWorkGuard {
    authorization: WorkAuthorization,
    started_epoch: u64,
}

impl InFlightWorkGuard {
    pub fn authorization(&self) -> &WorkAuthorization {
        &self.authorization
    }

    pub const fn started_epoch(&self) -> u64 {
        self.started_epoch
    }

    /// Reauthorizes in-flight results before delivery to a caller, room or SSE stream.
    pub fn authorize_delivery(
        &self,
        bus: &RevocationBus,
        now: DateTime<Utc>,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        bus.reauthorize_pre_delivery(&self.authorization, now)
    }

    /// Reauthorizes in-flight results before persisting artifacts, memories or cache entries.
    pub fn authorize_persistence(
        &self,
        bus: &RevocationBus,
        now: DateTime<Utc>,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        bus.reauthorize_pre_persistence(&self.authorization, now)
    }
}

/// One operation inside a bot handoff batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotHandoffStep<P> {
    pub operation_id: String,
    pub depends_on: Vec<String>,
    pub authorization: WorkAuthorization,
    pub payload: P,
}

/// Per-operation outcome produced by [`execute_bot_handoff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotHandoffOutcome<O> {
    /// Operation passed pre-execution, execution, pre-delivery and pre-persistence gates.
    Completed {
        operation_id: String,
        output: O,
        pre_execution: ReauthorizationProof,
        pre_delivery: ReauthorizationProof,
        pre_persistence: ReauthorizationProof,
    },
    /// Operation was rejected by a reauthorization gate (revoked or expired).
    Blocked {
        operation_id: String,
        denial: ReauthorizationDenied,
    },
    /// Operation was skipped because an explicit upstream dependency failed or was blocked.
    BlockedByDependency {
        operation_id: String,
        failed_dependency_id: String,
    },
}

/// Summary report returned by [`execute_bot_handoff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotHandoffReport<O> {
    pub outcomes: Vec<BotHandoffOutcome<O>>,
}

impl<O> BotHandoffReport<O> {
    pub fn completed_ids(&self) -> Vec<&str> {
        self.outcomes
            .iter()
            .filter_map(|outcome| match outcome {
                BotHandoffOutcome::Completed { operation_id, .. } => Some(operation_id.as_str()),
                _ => None,
            })
            .collect()
    }

    pub fn blocked_ids(&self) -> Vec<&str> {
        self.outcomes
            .iter()
            .filter_map(|outcome| match outcome {
                BotHandoffOutcome::Blocked { operation_id, .. }
                | BotHandoffOutcome::BlockedByDependency { operation_id, .. } => {
                    Some(operation_id.as_str())
                }
                BotHandoffOutcome::Completed { .. } => None,
            })
            .collect()
    }
}

/// Executes a bot handoff sequence with independent per-operation pre-execution,
/// pre-delivery and pre-persistence reauthorization gates.
///
/// An expired or revoked authorization blocks only the affected operation (and
/// operations declaring it in `depends_on`) while unrelated permitted operations
/// execute, deliver and persist normally.
pub fn execute_bot_handoff<P, O, F>(
    bus: &RevocationBus,
    steps: Vec<BotHandoffStep<P>>,
    run_step: F,
) -> BotHandoffReport<O>
where
    F: FnMut(&BotHandoffStep<P>, &ReauthorizationProof) -> (O, DateTime<Utc>, DateTime<Utc>),
{
    execute_bot_handoff_with_clock(
        bus,
        steps,
        |_| DateTime::<Utc>::from(SystemTime::now()),
        run_step,
    )
}

/// Deterministic variant of [`execute_bot_handoff`] accepting an explicit
/// `start_clock` and returning `(output, delivery_now, persistence_now)` from
/// `run_step` so tests can simulate exact mid-handoff expiry or revocation
/// without wall-clock flakiness.
pub fn execute_bot_handoff_with_clock<P, O, F>(
    bus: &RevocationBus,
    steps: Vec<BotHandoffStep<P>>,
    mut start_clock: impl FnMut(&str) -> DateTime<Utc>,
    mut run_step: F,
) -> BotHandoffReport<O>
where
    F: FnMut(&BotHandoffStep<P>, &ReauthorizationProof) -> (O, DateTime<Utc>, DateTime<Utc>),
{
    let mut completed_ops: BTreeSet<String> = BTreeSet::new();
    let mut outcomes = Vec::with_capacity(steps.len());

    for step in steps {
        if let Some(missing_dep) = step
            .depends_on
            .iter()
            .find(|dep| !completed_ops.contains(dep.as_str()))
        {
            outcomes.push(BotHandoffOutcome::BlockedByDependency {
                operation_id: step.operation_id,
                failed_dependency_id: missing_dep.clone(),
            });
            continue;
        }

        let start_now = start_clock(&step.operation_id);
        let pre_execution = match bus.reauthorize_pre_execution(&step.authorization, start_now) {
            Ok(proof) => proof,
            Err(denial) => {
                outcomes.push(BotHandoffOutcome::Blocked {
                    operation_id: step.operation_id,
                    denial,
                });
                continue;
            }
        };

        let (output, delivery_now, persistence_now) = run_step(&step, &pre_execution);

        let pre_delivery = match bus.reauthorize_pre_delivery(&step.authorization, delivery_now) {
            Ok(proof) => proof,
            Err(denial) => {
                outcomes.push(BotHandoffOutcome::Blocked {
                    operation_id: step.operation_id,
                    denial,
                });
                continue;
            }
        };

        let pre_persistence =
            match bus.reauthorize_pre_persistence(&step.authorization, persistence_now) {
                Ok(proof) => proof,
                Err(denial) => {
                    outcomes.push(BotHandoffOutcome::Blocked {
                        operation_id: step.operation_id,
                        denial,
                    });
                    continue;
                }
            };

        completed_ops.insert(step.operation_id.clone());
        outcomes.push(BotHandoffOutcome::Completed {
            operation_id: step.operation_id,
            output,
            pre_execution,
            pre_delivery,
            pre_persistence,
        });
    }

    BotHandoffReport { outcomes }
}

/// Synchronous invalidation listener registered by attached caches.
///
/// Returns the number of cache entries purged for the received event.
pub(crate) trait RevocationListener: Send + Sync {
    fn on_revocation(
        &self,
        event: &RevocationEvent,
        invalidated_grants: &BTreeSet<String>,
    ) -> usize;
}

#[derive(Default)]
struct RevocationState {
    epoch: u64,
    revoked_bindings: HashMap<String, u64>,
    disconnected_accounts: HashMap<(String, AccountRef), u64>,
    removed_room_members: HashMap<(String, String), u64>,
    room_membership_epochs: HashMap<String, u64>,
    revoked_principals: HashMap<String, u64>,
    min_policy_versions: HashMap<String, u64>,
    bindings: BTreeMap<String, TrackedServiceBinding>,
    grants: BTreeMap<String, AuthorizationGrant>,
    disclosures: BTreeMap<String, PendingDisclosure>,
    listeners: Vec<Weak<dyn RevocationListener>>,
}

/// Centralized monotonic policy-epoch revocation bus.
///
/// All revocation, disconnection, room-membership removal, grant expiry and
/// policy-version updates advance the monotonic epoch, cascade invalidation
/// across tracked grants and pending disclosures, synchronously purge all
/// attached [`crate::auth_cache::AuthPartitionedCache`] instances, and emit a
/// broadcast [`RevocationEvent`] in strict monotonic epoch order within `<= 1s`.
pub struct RevocationBus {
    /// Serializes revocation mutation + listener purge + broadcast send so
    /// concurrent revocations always deliver events in strict monotonic epoch
    /// order while remaining deadlock-free with [`AuthPartitionedCache`].
    dispatch_lock: Mutex<()>,
    state: RwLock<RevocationState>,
    tx: broadcast::Sender<RevocationEvent>,
}

impl fmt::Debug for RevocationBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevocationBus")
            .field("epoch", &self.epoch())
            .finish()
    }
}

impl RevocationBus {
    /// Creates a new revocation bus initialized at monotonic epoch `1`.
    pub fn new() -> Arc<Self> {
        let (tx, _) = broadcast::channel(REVOCATION_BROADCAST_CAPACITY);
        Arc::new(Self {
            dispatch_lock: Mutex::new(()),
            state: RwLock::new(RevocationState {
                epoch: 1,
                ..RevocationState::default()
            }),
            tx,
        })
    }

    /// Returns the current monotonic revocation epoch (`>= 1`).
    pub fn epoch(&self) -> u64 {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .epoch
    }

    /// Returns the minimum active `policy_version` (`>= 1`) for `principal_id`.
    pub fn min_policy_version(&self, principal_id: &PrincipalId) -> u64 {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .min_policy_versions
            .get(principal_id.as_str())
            .copied()
            .unwrap_or(1)
    }

    /// Subscribes to async [`RevocationEvent`] notifications.
    pub fn subscribe(&self) -> broadcast::Receiver<RevocationEvent> {
        self.tx.subscribe()
    }

    /// Registers a `ServiceBinding` so account disconnection cascades to its
    /// dependent bindings, grants, disclosures and caches.
    pub fn register_service_binding(
        &self,
        reg: ServiceBindingRegistration,
    ) -> Result<u64, RevocationError> {
        let binding_id = validate_prefixed_identifier(&reg.binding_id, "binding_id")?;
        if reg.policy_version == 0 {
            return Err(RevocationError::InvalidPolicyVersion);
        }
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.bindings.contains_key(&binding_id) {
            return Err(RevocationError::DuplicateIdentifier {
                field: "binding_id",
                id: binding_id,
            });
        }
        check_principal_and_version_locked(&state, &reg.owner_principal_id, reg.policy_version)
            .map_err(RevocationError::AlreadyRevoked)?;
        if let Some(&epoch) = state.revoked_bindings.get(&binding_id) {
            return Err(RevocationError::AlreadyRevoked(
                RevocationReason::ServiceBindingRevoked { binding_id, epoch },
            ));
        }
        let account_key = (
            reg.owner_principal_id.as_str().to_string(),
            reg.account_ref.clone(),
        );
        if let Some(&epoch) = state.disconnected_accounts.get(&account_key) {
            return Err(RevocationError::AlreadyRevoked(
                RevocationReason::AccountDisconnected {
                    owner_principal_id: account_key.0,
                    account_ref: account_key.1,
                    epoch,
                },
            ));
        }
        state.bindings.insert(
            binding_id,
            TrackedServiceBinding {
                owner_principal_id: reg.owner_principal_id,
                account_ref: reg.account_ref,
                policy_version: reg.policy_version,
            },
        );
        Ok(state.epoch)
    }

    /// Registers an [`AuthorizationGrant`] after validating scopes, expiry and
    /// active non-revoked policy state.
    pub fn register_grant(
        &self,
        spec: AuthorizationGrantSpec,
    ) -> Result<AuthorizationGrant, RevocationError> {
        let grant_id = validate_prefixed_identifier(&spec.grant_id, "grant_id")?;
        let binding_id = match spec.binding_id {
            Some(raw) => Some(validate_prefixed_identifier(&raw, "binding_id")?),
            None => None,
        };
        if spec.policy_version == 0 {
            return Err(RevocationError::InvalidPolicyVersion);
        }
        if spec.expires_at <= spec.issued_at {
            return Err(RevocationError::InvalidExpiry {
                reason: "grant expires_at must be strictly after issued_at",
            });
        }
        if spec.scopes.is_empty()
            || spec
                .scopes
                .iter()
                .any(|scope| !scope.is_supported_read_only() || scope.is_forbidden_write_scope())
        {
            return Err(RevocationError::EmptyOrUnsupportedScopes);
        }

        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.grants.contains_key(&grant_id) {
            return Err(RevocationError::DuplicateIdentifier {
                field: "grant_id",
                id: grant_id,
            });
        }
        check_principal_and_version_locked(&state, &spec.owner_principal_id, spec.policy_version)
            .map_err(RevocationError::AlreadyRevoked)?;
        if let Some(ref b_id) = binding_id {
            if let Some(&epoch) = state.revoked_bindings.get(b_id) {
                return Err(RevocationError::AlreadyRevoked(
                    RevocationReason::ServiceBindingRevoked {
                        binding_id: b_id.clone(),
                        epoch,
                    },
                ));
            }
            if let Some(tracked) = state.bindings.get(b_id) {
                if tracked.owner_principal_id != spec.owner_principal_id
                    || tracked.account_ref != spec.account_ref
                {
                    return Err(RevocationError::AlreadyRevoked(
                        RevocationReason::GrantContextMismatch {
                            grant_id,
                            field: "binding_id".to_string(),
                        },
                    ));
                }
            }
        }
        let account_key = (
            spec.owner_principal_id.as_str().to_string(),
            spec.account_ref.clone(),
        );
        if let Some(&epoch) = state.disconnected_accounts.get(&account_key) {
            return Err(RevocationError::AlreadyRevoked(
                RevocationReason::AccountDisconnected {
                    owner_principal_id: account_key.0,
                    account_ref: account_key.1,
                    epoch,
                },
            ));
        }
        if let Some(ref room_id) = spec.room_id {
            let member_key = (
                room_id.as_str().to_string(),
                spec.owner_principal_id.as_str().to_string(),
            );
            if let Some(&epoch) = state.removed_room_members.get(&member_key) {
                return Err(RevocationError::AlreadyRevoked(
                    RevocationReason::RoomMemberRemoved {
                        room_id: member_key.0,
                        principal_id: member_key.1,
                        epoch,
                    },
                ));
            }
        }

        let grant = AuthorizationGrant {
            grant_id: grant_id.clone(),
            owner_principal_id: spec.owner_principal_id,
            acting_bot_id: spec.acting_bot_id,
            room_id: spec.room_id,
            binding_id,
            account_ref: spec.account_ref,
            scopes: spec.scopes,
            policy_version: spec.policy_version,
            issued_epoch: state.epoch,
            issued_at: spec.issued_at,
            expires_at: spec.expires_at,
            status: GrantStatus::Active,
        };
        state.grants.insert(grant_id, grant.clone());
        Ok(grant)
    }

    /// Returns a snapshot of a tracked [`AuthorizationGrant`].
    pub fn get_grant(&self, grant_id: &str) -> Option<AuthorizationGrant> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .grants
            .get(grant_id)
            .cloned()
    }

    /// Registers a content- and audience-bound [`PendingDisclosure`] proposal
    /// (PRD R006 / R007).
    pub fn register_pending_disclosure(
        &self,
        spec: PendingDisclosureSpec,
    ) -> Result<PendingDisclosure, RevocationError> {
        let disclosure_id = validate_prefixed_identifier(&spec.disclosure_id, "disclosure_id")?;
        let source_binding_id = match spec.source_binding_id {
            Some(raw) => Some(validate_prefixed_identifier(&raw, "source_binding_id")?),
            None => None,
        };
        let source_grant_id = match spec.source_grant_id {
            Some(raw) => Some(validate_prefixed_identifier(&raw, "source_grant_id")?),
            None => None,
        };
        validate_sha256_hex(&spec.content_sha256)?;
        if spec.policy_version == 0 {
            return Err(RevocationError::InvalidPolicyVersion);
        }
        if spec.expires_at <= spec.created_at {
            return Err(RevocationError::InvalidExpiry {
                reason: "disclosure expires_at must be strictly after created_at",
            });
        }

        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.disclosures.contains_key(&disclosure_id) {
            return Err(RevocationError::DuplicateIdentifier {
                field: "disclosure_id",
                id: disclosure_id,
            });
        }
        check_principal_and_version_locked(&state, &spec.owner_principal_id, spec.policy_version)
            .map_err(RevocationError::AlreadyRevoked)?;
        let mut resolved_account_ref = spec.account_ref;
        if let Some(ref b_id) = source_binding_id {
            if let Some(&epoch) = state.revoked_bindings.get(b_id) {
                return Err(RevocationError::AlreadyRevoked(
                    RevocationReason::ServiceBindingRevoked {
                        binding_id: b_id.clone(),
                        epoch,
                    },
                ));
            }
            if let Some(tracked) = state.bindings.get(b_id) {
                if tracked.owner_principal_id != spec.owner_principal_id {
                    return Err(RevocationError::AlreadyRevoked(
                        RevocationReason::DisclosureOwnerMismatch { disclosure_id },
                    ));
                }
                match &resolved_account_ref {
                    Some(acct) if acct != &tracked.account_ref => {
                        return Err(RevocationError::AlreadyRevoked(
                            RevocationReason::GrantContextMismatch {
                                grant_id: b_id.clone(),
                                field: "account_ref".to_string(),
                            },
                        ));
                    }
                    None => resolved_account_ref = Some(tracked.account_ref.clone()),
                    Some(_) => {}
                }
            }
        }
        if let Some(ref acct) = resolved_account_ref {
            let key = (spec.owner_principal_id.as_str().to_string(), acct.clone());
            if let Some(&epoch) = state.disconnected_accounts.get(&key) {
                return Err(RevocationError::AlreadyRevoked(
                    RevocationReason::AccountDisconnected {
                        owner_principal_id: key.0,
                        account_ref: key.1,
                        epoch,
                    },
                ));
            }
        }
        let member_key = (
            spec.destination_room_id.as_str().to_string(),
            spec.owner_principal_id.as_str().to_string(),
        );
        if let Some(&epoch) = state.removed_room_members.get(&member_key) {
            return Err(RevocationError::AlreadyRevoked(
                RevocationReason::RoomMemberRemoved {
                    room_id: member_key.0,
                    principal_id: member_key.1,
                    epoch,
                },
            ));
        }
        if let Some(ref g_id) = source_grant_id {
            let Some(grant) = state.grants.get(g_id) else {
                return Err(RevocationError::NotFound {
                    field: "source_grant_id",
                    id: g_id.clone(),
                });
            };
            if grant.owner_principal_id != spec.owner_principal_id {
                return Err(RevocationError::AlreadyRevoked(
                    RevocationReason::GrantContextMismatch {
                        grant_id: g_id.clone(),
                        field: "owner_principal_id".to_string(),
                    },
                ));
            }
            if resolved_account_ref.is_none() {
                resolved_account_ref = Some(grant.account_ref.clone());
            }
            match &grant.status {
                GrantStatus::Active => {
                    if spec.created_at >= grant.expires_at {
                        return Err(RevocationError::AlreadyRevoked(
                            RevocationReason::GrantExpired {
                                grant_id: g_id.clone(),
                                expires_at: grant.expires_at,
                                epoch: state.epoch,
                            },
                        ));
                    }
                }
                GrantStatus::Revoked { reason, .. } => {
                    return Err(RevocationError::AlreadyRevoked(reason.clone()));
                }
                GrantStatus::Expired { epoch } => {
                    return Err(RevocationError::AlreadyRevoked(
                        RevocationReason::GrantExpired {
                            grant_id: g_id.clone(),
                            expires_at: grant.expires_at,
                            epoch: *epoch,
                        },
                    ));
                }
            }
        }

        let disclosure = PendingDisclosure {
            disclosure_id: disclosure_id.clone(),
            owner_principal_id: spec.owner_principal_id,
            requester_bot_id: spec.requester_bot_id,
            destination_room_id: spec.destination_room_id,
            source_binding_id,
            account_ref: resolved_account_ref,
            source_grant_id,
            audience_scope: spec.audience_scope,
            content_sha256: spec.content_sha256,
            policy_version: spec.policy_version,
            issued_epoch: state.epoch,
            created_at: spec.created_at,
            expires_at: spec.expires_at,
            status: DisclosureStatus::Pending,
        };
        state.disclosures.insert(disclosure_id, disclosure.clone());
        Ok(disclosure)
    }

    /// Returns a snapshot of a tracked [`PendingDisclosure`].
    pub fn get_disclosure(&self, disclosure_id: &str) -> Option<PendingDisclosure> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .disclosures
            .get(disclosure_id)
            .cloned()
    }

    /// Explicitly approves a pending disclosure proposal after verifying human
    /// owner authority, exact content digest, exact audience, destination room,
    /// expiry and non-revoked dependencies (R006 / R007).
    ///
    /// Changed content or audience immediately invalidates the proposal.
    pub fn approve_disclosure(
        &self,
        disclosure_id: &str,
        authorizer: &Principal,
        expected_content_sha256: &str,
        expected_audience_scope: DisclosureAudienceScope,
        expected_destination_room_id: &RoomId,
        now: DateTime<Utc>,
    ) -> Result<PendingDisclosure, RevocationError> {
        if authorizer.kind() != PrincipalKind::Human {
            return Err(RevocationError::BotSelfApprovalForbidden);
        }
        validate_sha256_hex(expected_content_sha256)?;

        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_epoch = state.epoch;
        let RevocationState {
            revoked_bindings,
            disconnected_accounts,
            removed_room_members,
            room_membership_epochs,
            revoked_principals,
            min_policy_versions,
            grants,
            disclosures,
            ..
        } = &mut *state;

        let Some(entry) = disclosures.get_mut(disclosure_id) else {
            return Err(RevocationError::NotFound {
                field: "disclosure_id",
                id: disclosure_id.to_string(),
            });
        };
        if authorizer.id() != &entry.owner_principal_id {
            return Err(RevocationError::UnauthorizedApprover);
        }
        if !matches!(entry.status, DisclosureStatus::Pending) {
            return Err(RevocationError::DisclosureNotPending {
                disclosure_id: entry.disclosure_id.clone(),
            });
        }
        if now >= entry.expires_at {
            entry.status = DisclosureStatus::Expired {
                epoch: current_epoch,
            };
            return Err(RevocationError::AlreadyRevoked(
                RevocationReason::DisclosureExpired {
                    disclosure_id: entry.disclosure_id.clone(),
                    expires_at: entry.expires_at,
                },
            ));
        }
        if entry.content_sha256 != expected_content_sha256 {
            let reason = RevocationReason::DisclosureContentChanged {
                disclosure_id: entry.disclosure_id.clone(),
            };
            entry.status = DisclosureStatus::Invalidated {
                epoch: current_epoch,
                reason: reason.clone(),
            };
            return Err(RevocationError::AlreadyRevoked(reason));
        }
        if entry.audience_scope != expected_audience_scope
            || &entry.destination_room_id != expected_destination_room_id
        {
            let reason = RevocationReason::DisclosureAudienceChanged {
                disclosure_id: entry.disclosure_id.clone(),
            };
            entry.status = DisclosureStatus::Invalidated {
                epoch: current_epoch,
                reason: reason.clone(),
            };
            return Err(RevocationError::AlreadyRevoked(reason));
        }

        // Verify all upstream dependencies are still active.
        if let Err(reason) = check_disclosure_dependencies_fields(
            current_epoch,
            revoked_principals,
            min_policy_versions,
            revoked_bindings,
            disconnected_accounts,
            removed_room_members,
            room_membership_epochs,
            grants,
            entry,
            now,
        ) {
            entry.status = DisclosureStatus::Invalidated {
                epoch: current_epoch,
                reason: reason.clone(),
            };
            return Err(RevocationError::AlreadyRevoked(reason));
        }

        entry.status = DisclosureStatus::Approved {
            authorizer_principal_id: authorizer.id().as_str().to_string(),
            approved_at: now,
            approved_epoch: current_epoch,
        };
        Ok(entry.clone())
    }

    /// Atomically verifies and consumes an approved single-use disclosure at
    /// delivery time.
    pub fn consume_approved_disclosure(
        &self,
        disclosure_id: &str,
        owner_principal_id: &PrincipalId,
        expected_content_sha256: &str,
        expected_audience_scope: DisclosureAudienceScope,
        expected_destination_room_id: &RoomId,
        now: DateTime<Utc>,
    ) -> Result<PendingDisclosure, ReauthorizationDenied> {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_epoch = state.epoch;
        let deny = |reason: RevocationReason| ReauthorizationDenied {
            operation_id: disclosure_id.to_string(),
            stage: ReauthorizationStage::PreDelivery,
            reason,
            current_epoch,
            checked_at: now,
        };
        let RevocationState {
            revoked_bindings,
            disconnected_accounts,
            removed_room_members,
            room_membership_epochs,
            revoked_principals,
            min_policy_versions,
            grants,
            disclosures,
            ..
        } = &mut *state;

        let Some(entry) = disclosures.get_mut(disclosure_id) else {
            return Err(deny(RevocationReason::DisclosureNotFound {
                disclosure_id: disclosure_id.to_string(),
            }));
        };
        if let Err(reason) = check_disclosure_delivery_fields(
            current_epoch,
            revoked_principals,
            min_policy_versions,
            revoked_bindings,
            disconnected_accounts,
            removed_room_members,
            room_membership_epochs,
            grants,
            entry,
            owner_principal_id,
            Some(expected_destination_room_id),
            Some(expected_content_sha256),
            Some(expected_audience_scope),
            now,
        ) {
            return Err(deny(reason));
        }

        entry.status = DisclosureStatus::Consumed {
            consumed_at: now,
            consumed_epoch: current_epoch,
        };
        Ok(entry.clone())
    }

    /// Immediately revokes a `ServiceBinding`, advancing `revocation_epoch` and
    /// synchronously invalidating dependent grants, pending disclosures and
    /// cached entries within `<= 1s`.
    pub fn revoke_service_binding(
        &self,
        binding_id: impl AsRef<str>,
        revoked_at: DateTime<Utc>,
    ) -> Result<RevocationReceipt, RevocationError> {
        let binding_id = validate_prefixed_identifier(binding_id.as_ref(), "binding_id")?;
        self.apply_revocation(|state, epoch| {
            state.revoked_bindings.insert(binding_id.clone(), epoch);
            let (owner_principal_id, account_ref, policy_version) =
                match state.bindings.get(&binding_id) {
                    Some(binding) => (
                        Some(binding.owner_principal_id.as_str().to_string()),
                        Some(binding.account_ref.clone()),
                        state
                            .min_policy_versions
                            .get(binding.owner_principal_id.as_str())
                            .copied()
                            .unwrap_or(binding.policy_version),
                    ),
                    None => (None, None, 1),
                };

            let reason = RevocationReason::ServiceBindingRevoked {
                binding_id: binding_id.clone(),
                epoch,
            };
            let invalidated_grants = invalidate_grants_matching(state, epoch, &reason, |grant| {
                grant.binding_id.as_deref() == Some(binding_id.as_str())
            });
            let invalidated_disclosures =
                invalidate_disclosures_matching(state, epoch, &reason, |disclosure| {
                    disclosure.source_binding_id.as_deref() == Some(binding_id.as_str())
                        || disclosure
                            .source_grant_id
                            .as_deref()
                            .is_some_and(|gid| invalidated_grants.contains(gid))
                });

            let event = RevocationEvent::ServiceBindingRevoked {
                binding_id,
                owner_principal_id,
                account_ref,
                epoch,
                revoked_at,
            };
            Ok((
                event,
                policy_version,
                invalidated_grants,
                invalidated_disclosures,
            ))
        })
    }

    /// Immediately disconnects an account (`(owner_principal_id, account_ref)`),
    /// revoking all bindings on that account, advancing `revocation_epoch` and
    /// invalidating dependent grants, pending disclosures and cached entries
    /// within `<= 1s`.
    pub fn disconnect_account(
        &self,
        owner_principal_id: &PrincipalId,
        account_ref: AccountRef,
        disconnected_at: DateTime<Utc>,
    ) -> Result<RevocationReceipt, RevocationError> {
        let owner_str = owner_principal_id.as_str().to_string();
        self.apply_revocation(|state, epoch| {
            state
                .disconnected_accounts
                .insert((owner_str.clone(), account_ref.clone()), epoch);

            let mut affected_binding_ids = Vec::new();
            for (binding_id, binding) in &state.bindings {
                if binding.owner_principal_id.as_str() == owner_str
                    && binding.account_ref == account_ref
                {
                    affected_binding_ids.push(binding_id.clone());
                }
            }
            for b_id in &affected_binding_ids {
                state.revoked_bindings.insert(b_id.clone(), epoch);
            }
            let affected_binding_set: BTreeSet<String> =
                affected_binding_ids.iter().cloned().collect();

            let reason = RevocationReason::AccountDisconnected {
                owner_principal_id: owner_str.clone(),
                account_ref: account_ref.clone(),
                epoch,
            };
            let invalidated_grants = invalidate_grants_matching(state, epoch, &reason, |grant| {
                (grant.owner_principal_id.as_str() == owner_str && grant.account_ref == account_ref)
                    || grant
                        .binding_id
                        .as_deref()
                        .is_some_and(|bid| affected_binding_set.contains(bid))
            });
            let invalidated_disclosures =
                invalidate_disclosures_matching(state, epoch, &reason, |disclosure| {
                    (disclosure.owner_principal_id.as_str() == owner_str
                        && disclosure.account_ref.as_ref() == Some(&account_ref))
                        || disclosure
                            .source_binding_id
                            .as_deref()
                            .is_some_and(|bid| affected_binding_set.contains(bid))
                        || disclosure
                            .source_grant_id
                            .as_deref()
                            .is_some_and(|gid| invalidated_grants.contains(gid))
                });

            let policy_version = state
                .min_policy_versions
                .get(&owner_str)
                .copied()
                .unwrap_or(1);

            let event = RevocationEvent::AccountDisconnected {
                owner_principal_id: owner_str,
                account_ref,
                affected_binding_ids,
                epoch,
                disconnected_at,
            };
            Ok((
                event,
                policy_version,
                invalidated_grants,
                invalidated_disclosures,
            ))
        })
    }

    /// Immediately removes a member from a room, advancing `revocation_epoch`
    /// and invalidating the member's room grants, pending/approved disclosures
    /// targeting that room (audience changed, R006) and dependent cache entries
    /// within `<= 1s`.
    pub fn remove_room_member(
        &self,
        room_id: &RoomId,
        principal_id: &PrincipalId,
        removed_at: DateTime<Utc>,
    ) -> Result<RevocationReceipt, RevocationError> {
        let room_str = room_id.as_str().to_string();
        let principal_str = principal_id.as_str().to_string();
        self.apply_revocation(|state, epoch| {
            state
                .removed_room_members
                .insert((room_str.clone(), principal_str.clone()), epoch);
            state.room_membership_epochs.insert(room_str.clone(), epoch);

            let reason = RevocationReason::RoomMemberRemoved {
                room_id: room_str.clone(),
                principal_id: principal_str.clone(),
                epoch,
            };
            let invalidated_grants = invalidate_grants_matching(state, epoch, &reason, |grant| {
                grant.owner_principal_id.as_str() == principal_str
                    && grant.room_id.as_ref().map(RoomId::as_str) == Some(room_str.as_str())
            });
            let invalidated_disclosures =
                invalidate_disclosures_matching(state, epoch, &reason, |disclosure| {
                    let targets_room = disclosure.destination_room_id.as_str() == room_str;
                    let owner_removed_in_room =
                        targets_room && disclosure.owner_principal_id.as_str() == principal_str;
                    let audience_changed =
                        targets_room && disclosure.audience_scope.includes_room_audience();
                    let grant_invalidated = disclosure
                        .source_grant_id
                        .as_deref()
                        .is_some_and(|gid| invalidated_grants.contains(gid));
                    owner_removed_in_room || audience_changed || grant_invalidated
                });

            let policy_version = state
                .min_policy_versions
                .get(&principal_str)
                .copied()
                .unwrap_or(1);

            let event = RevocationEvent::RoomMemberRemoved {
                room_id: room_str,
                principal_id: principal_str,
                epoch,
                removed_at,
            };
            Ok((
                event,
                policy_version,
                invalidated_grants,
                invalidated_disclosures,
            ))
        })
    }

    /// Explicitly expires an active grant, advancing `revocation_epoch` and
    /// synchronously invalidating dependent disclosures and cached entries
    /// within `<= 1s`.
    ///
    /// Fails closed with [`RevocationError::AlreadyRevoked`] if the grant is
    /// already in a terminal (`Revoked` or `Expired`) state, preserving its
    /// existing status and avoiding duplicate epoch advances.
    pub fn expire_grant(
        &self,
        grant_id: impl AsRef<str>,
        expired_at: DateTime<Utc>,
    ) -> Result<RevocationReceipt, RevocationError> {
        let grant_id = validate_prefixed_identifier(grant_id.as_ref(), "grant_id")?;
        self.apply_revocation(|state, epoch| {
            let (owner_str, expires_at) = {
                let Some(grant) = state.grants.get_mut(&grant_id) else {
                    return Err(RevocationError::NotFound {
                        field: "grant_id",
                        id: grant_id.clone(),
                    });
                };
                match &grant.status {
                    GrantStatus::Active => {
                        grant.status = GrantStatus::Expired { epoch };
                        if expired_at < grant.expires_at {
                            grant.expires_at = expired_at;
                        }
                        (
                            grant.owner_principal_id.as_str().to_string(),
                            grant.expires_at,
                        )
                    }
                    GrantStatus::Revoked { reason, .. } => {
                        return Err(RevocationError::AlreadyRevoked(reason.clone()));
                    }
                    GrantStatus::Expired {
                        epoch: expired_epoch,
                    } => {
                        return Err(RevocationError::AlreadyRevoked(
                            RevocationReason::GrantExpired {
                                grant_id: grant_id.clone(),
                                expires_at: grant.expires_at,
                                epoch: *expired_epoch,
                            },
                        ));
                    }
                }
            };

            let mut invalidated_grants = BTreeSet::new();
            invalidated_grants.insert(grant_id.clone());

            let reason = RevocationReason::GrantExpired {
                grant_id: grant_id.clone(),
                expires_at,
                epoch,
            };
            let invalidated_disclosures =
                invalidate_disclosures_matching(state, epoch, &reason, |disclosure| {
                    disclosure.source_grant_id.as_deref() == Some(grant_id.as_str())
                });

            let policy_version = state
                .min_policy_versions
                .get(&owner_str)
                .copied()
                .unwrap_or(1);

            let event = RevocationEvent::GrantExpired {
                grant_id,
                owner_principal_id: owner_str,
                epoch,
                expired_at,
            };
            Ok((
                event,
                policy_version,
                invalidated_grants,
                invalidated_disclosures,
            ))
        })
    }

    /// Explicitly revokes an active grant before its natural expiry.
    ///
    /// Fails closed with [`RevocationError::AlreadyRevoked`] if the grant is
    /// already in a terminal (`Revoked` or `Expired`) state.
    pub fn revoke_grant(
        &self,
        grant_id: impl AsRef<str>,
        revoked_at: DateTime<Utc>,
    ) -> Result<RevocationReceipt, RevocationError> {
        let grant_id = validate_prefixed_identifier(grant_id.as_ref(), "grant_id")?;
        self.apply_revocation(|state, epoch| {
            let reason = RevocationReason::GrantRevoked {
                grant_id: grant_id.clone(),
                epoch,
            };
            let owner_str = {
                let Some(grant) = state.grants.get_mut(&grant_id) else {
                    return Err(RevocationError::NotFound {
                        field: "grant_id",
                        id: grant_id.clone(),
                    });
                };
                match &grant.status {
                    GrantStatus::Active => {
                        grant.status = GrantStatus::Revoked {
                            epoch,
                            reason: reason.clone(),
                        };
                        grant.owner_principal_id.as_str().to_string()
                    }
                    GrantStatus::Revoked { reason, .. } => {
                        return Err(RevocationError::AlreadyRevoked(reason.clone()));
                    }
                    GrantStatus::Expired {
                        epoch: expired_epoch,
                    } => {
                        return Err(RevocationError::AlreadyRevoked(
                            RevocationReason::GrantExpired {
                                grant_id: grant_id.clone(),
                                expires_at: grant.expires_at,
                                epoch: *expired_epoch,
                            },
                        ));
                    }
                }
            };

            let mut invalidated_grants = BTreeSet::new();
            invalidated_grants.insert(grant_id.clone());

            let invalidated_disclosures =
                invalidate_disclosures_matching(state, epoch, &reason, |disclosure| {
                    disclosure.source_grant_id.as_deref() == Some(grant_id.as_str())
                });

            let policy_version = state
                .min_policy_versions
                .get(&owner_str)
                .copied()
                .unwrap_or(1);

            let event = RevocationEvent::GrantRevoked {
                grant_id,
                owner_principal_id: owner_str,
                epoch,
                revoked_at,
            };
            Ok((
                event,
                policy_version,
                invalidated_grants,
                invalidated_disclosures,
            ))
        })
    }

    /// Sweeps all active grants whose `expires_at <= now`, advancing
    /// `revocation_epoch` and purging dependent disclosures and caches for each
    /// expired grant.
    ///
    /// Grants that concurrently transitioned to a terminal state (`Revoked` or
    /// `Expired`) before the write lock is acquired are skipped cleanly without
    /// overwriting their status or emitting duplicate epochs.
    ///
    /// Note that reauthorization gates and cache lookups ALSO enforce
    /// `now >= expires_at` immediately without waiting for a sweep.
    pub fn sweep_expired_grants(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<RevocationReceipt>, RevocationError> {
        let expired_ids: Vec<String> = {
            let state = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .grants
                .values()
                .filter(|g| matches!(g.status, GrantStatus::Active) && now >= g.expires_at)
                .map(|g| g.grant_id.clone())
                .collect()
        };

        let mut receipts = Vec::with_capacity(expired_ids.len());
        for grant_id in expired_ids {
            match self.expire_grant(&grant_id, now) {
                Ok(receipt) => receipts.push(receipt),
                Err(RevocationError::AlreadyRevoked(_)) => continue,
                Err(err) => return Err(err),
            }
        }
        Ok(receipts)
    }

    /// Immediately revokes a principal across all bindings, grants, disclosures
    /// and attached caches.
    pub fn revoke_principal(
        &self,
        principal_id: &PrincipalId,
        revoked_at: DateTime<Utc>,
    ) -> Result<RevocationReceipt, RevocationError> {
        let principal_str = principal_id.as_str().to_string();
        self.apply_revocation(|state, epoch| {
            state
                .revoked_principals
                .insert(principal_str.clone(), epoch);
            let mut revoked_binding_ids = Vec::new();
            for (binding_id, binding) in &state.bindings {
                if binding.owner_principal_id.as_str() == principal_str {
                    revoked_binding_ids.push(binding_id.clone());
                }
            }
            for b_id in revoked_binding_ids {
                state.revoked_bindings.insert(b_id, epoch);
            }

            let reason = RevocationReason::PrincipalRevoked {
                principal_id: principal_str.clone(),
                epoch,
            };
            let invalidated_grants = invalidate_grants_matching(state, epoch, &reason, |grant| {
                grant.owner_principal_id.as_str() == principal_str
            });
            let invalidated_disclosures =
                invalidate_disclosures_matching(state, epoch, &reason, |disclosure| {
                    disclosure.owner_principal_id.as_str() == principal_str
                        || disclosure
                            .source_grant_id
                            .as_deref()
                            .is_some_and(|gid| invalidated_grants.contains(gid))
                });

            let policy_version = state
                .min_policy_versions
                .get(&principal_str)
                .copied()
                .unwrap_or(1);

            let event = RevocationEvent::PrincipalRevoked {
                principal_id: principal_str,
                epoch,
                revoked_at,
            };
            Ok((
                event,
                policy_version,
                invalidated_grants,
                invalidated_disclosures,
            ))
        })
    }

    /// Monotonically advances the minimum active `policy_version` for
    /// `principal_id`, immediately invalidating stale grants, pending
    /// disclosures and cache entries bound to older policy versions.
    pub fn advance_policy_version(
        &self,
        principal_id: &PrincipalId,
        min_policy_version: u64,
        updated_at: DateTime<Utc>,
    ) -> Result<RevocationReceipt, RevocationError> {
        if min_policy_version == 0 {
            return Err(RevocationError::InvalidPolicyVersion);
        }
        let principal_str = principal_id.as_str().to_string();
        self.apply_revocation(|state, epoch| {
            let current = state
                .min_policy_versions
                .get(&principal_str)
                .copied()
                .unwrap_or(1);
            if min_policy_version <= current {
                return Err(RevocationError::PolicyVersionRegression {
                    current,
                    requested: min_policy_version,
                });
            }
            state
                .min_policy_versions
                .insert(principal_str.clone(), min_policy_version);

            let reason = RevocationReason::PolicyVersionSuperseded {
                principal_id: principal_str.clone(),
                policy_version: min_policy_version.saturating_sub(1),
                min_active_policy_version: min_policy_version,
                epoch,
            };
            let invalidated_grants = invalidate_grants_matching(state, epoch, &reason, |grant| {
                grant.owner_principal_id.as_str() == principal_str
                    && grant.policy_version < min_policy_version
            });
            let invalidated_disclosures =
                invalidate_disclosures_matching(state, epoch, &reason, |disclosure| {
                    (disclosure.owner_principal_id.as_str() == principal_str
                        && disclosure.policy_version < min_policy_version)
                        || disclosure
                            .source_grant_id
                            .as_deref()
                            .is_some_and(|gid| invalidated_grants.contains(gid))
                });

            let event = RevocationEvent::PolicyVersionAdvanced {
                principal_id: principal_str,
                min_policy_version,
                epoch,
                updated_at,
            };
            Ok((
                event,
                min_policy_version,
                invalidated_grants,
                invalidated_disclosures,
            ))
        })
    }

    /// Creates a [`QueuedWorkTicket`] capturing the current revocation epoch
    /// so queued work can be reauthorized when execution starts.
    pub fn enqueue_work(&self, mut auth: WorkAuthorization) -> QueuedWorkTicket {
        if auth.enqueued_epoch == 0 {
            auth.enqueued_epoch = self.epoch();
        }
        QueuedWorkTicket {
            authorization: auth,
        }
    }

    /// Pre-execution reauthorization gate for queued work (PRD R007).
    pub fn reauthorize_pre_execution(
        &self,
        auth: &WorkAuthorization,
        now: DateTime<Utc>,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        self.reauthorize_at_stage(auth, ReauthorizationStage::PreExecution, now)
    }

    /// Pre-delivery reauthorization gate for in-flight work before emitting
    /// results to a caller, room or SSE stream (PRD R007).
    pub fn reauthorize_pre_delivery(
        &self,
        auth: &WorkAuthorization,
        now: DateTime<Utc>,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        self.reauthorize_at_stage(auth, ReauthorizationStage::PreDelivery, now)
    }

    /// Pre-persistence reauthorization gate for in-flight work before storing
    /// derived artifacts, memories or cached entries (PRD R007).
    pub fn reauthorize_pre_persistence(
        &self,
        auth: &WorkAuthorization,
        now: DateTime<Utc>,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        self.reauthorize_at_stage(auth, ReauthorizationStage::PrePersistence, now)
    }

    fn reauthorize_at_stage(
        &self,
        auth: &WorkAuthorization,
        stage: ReauthorizationStage,
        now: DateTime<Utc>,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_epoch = state.epoch;
        let deny = |reason: RevocationReason| ReauthorizationDenied {
            operation_id: auth.operation_id.clone(),
            stage,
            reason,
            current_epoch,
            checked_at: now,
        };

        if auth.policy_version == 0 {
            return Err(deny(RevocationReason::InvalidPolicyVersion));
        }

        if auth.enqueued_epoch > current_epoch {
            return Err(deny(RevocationReason::StaleAuthorizationEpoch {
                observed_epoch: auth.enqueued_epoch,
                revoked_at_epoch: current_epoch,
            }));
        }

        if auth
            .required_scopes
            .iter()
            .any(|s| !s.is_supported_read_only() || s.is_forbidden_write_scope())
        {
            return Err(deny(RevocationReason::UnsupportedOrForbiddenScope));
        }

        if let Err(reason) = check_principal_and_version_locked(
            &state,
            &auth.owner_principal_id,
            auth.policy_version,
        ) {
            return Err(deny(reason));
        }

        let normalized_binding_id = match auth.binding_id.as_deref() {
            Some(raw) => match validate_prefixed_identifier(raw, "binding_id") {
                Ok(id) => Some(id),
                Err(_) => {
                    return Err(deny(RevocationReason::InvalidIdentifier {
                        field: "binding_id".to_string(),
                    }));
                }
            },
            None => None,
        };
        let normalized_grant_id = match auth.grant_id.as_deref() {
            Some(raw) => match validate_prefixed_identifier(raw, "grant_id") {
                Ok(id) => Some(id),
                Err(_) => {
                    return Err(deny(RevocationReason::InvalidIdentifier {
                        field: "grant_id".to_string(),
                    }));
                }
            },
            None => None,
        };
        let normalized_disclosure_id = match auth.disclosure_id.as_deref() {
            Some(raw) => match validate_prefixed_identifier(raw, "disclosure_id") {
                Ok(id) => Some(id),
                Err(_) => {
                    return Err(deny(RevocationReason::InvalidIdentifier {
                        field: "disclosure_id".to_string(),
                    }));
                }
            },
            None => None,
        };

        if let Some(ref binding_id) = normalized_binding_id {
            if let Some(&epoch) = state.revoked_bindings.get(binding_id) {
                return Err(deny(RevocationReason::ServiceBindingRevoked {
                    binding_id: binding_id.clone(),
                    epoch,
                }));
            }
            if let Some(tracked) = state.bindings.get(binding_id) {
                if tracked.owner_principal_id != auth.owner_principal_id {
                    return Err(deny(RevocationReason::GrantContextMismatch {
                        grant_id: binding_id.clone(),
                        field: "owner_principal_id".to_string(),
                    }));
                }
                if let Some(ref req_acct) = auth.account_ref {
                    if req_acct != &tracked.account_ref {
                        return Err(deny(RevocationReason::GrantContextMismatch {
                            grant_id: binding_id.clone(),
                            field: "account_ref".to_string(),
                        }));
                    }
                }
            }
        }

        if let Some(ref account_ref) = auth.account_ref {
            let key = (
                auth.owner_principal_id.as_str().to_string(),
                account_ref.clone(),
            );
            if let Some(&epoch) = state.disconnected_accounts.get(&key) {
                return Err(deny(RevocationReason::AccountDisconnected {
                    owner_principal_id: key.0,
                    account_ref: key.1,
                    epoch,
                }));
            }
        }

        if let Some(ref room_id) = auth.room_id {
            let key = (
                room_id.as_str().to_string(),
                auth.owner_principal_id.as_str().to_string(),
            );
            if let Some(&epoch) = state.removed_room_members.get(&key) {
                return Err(deny(RevocationReason::RoomMemberRemoved {
                    room_id: key.0,
                    principal_id: key.1,
                    epoch,
                }));
            }
        }

        if let Some(ref grant_id) = normalized_grant_id {
            if let Err(reason) = check_grant_for_work_locked(
                &state,
                grant_id,
                normalized_binding_id.as_deref(),
                auth,
                now,
            ) {
                return Err(deny(reason));
            }
        }

        if let Some(ref disclosure_id) = normalized_disclosure_id {
            let Some(disclosure) = state.disclosures.get(disclosure_id) else {
                return Err(deny(RevocationReason::DisclosureNotFound {
                    disclosure_id: disclosure_id.clone(),
                }));
            };
            let require_exact_binding = matches!(
                stage,
                ReauthorizationStage::PreDelivery | ReauthorizationStage::PrePersistence
            );
            if require_exact_binding && auth.expected_content_sha256.is_none() {
                return Err(deny(RevocationReason::DisclosureContentChanged {
                    disclosure_id: disclosure_id.clone(),
                }));
            }
            if require_exact_binding
                && (auth.expected_audience_scope.is_none() || auth.room_id.is_none())
            {
                return Err(deny(RevocationReason::DisclosureAudienceChanged {
                    disclosure_id: disclosure_id.clone(),
                }));
            }
            if let Err(reason) = check_disclosure_delivery_fields(
                state.epoch,
                &state.revoked_principals,
                &state.min_policy_versions,
                &state.revoked_bindings,
                &state.disconnected_accounts,
                &state.removed_room_members,
                &state.room_membership_epochs,
                &state.grants,
                disclosure,
                &auth.owner_principal_id,
                auth.room_id.as_ref(),
                auth.expected_content_sha256.as_deref(),
                auth.expected_audience_scope,
                now,
            ) {
                return Err(deny(reason));
            }
        }

        Ok(ReauthorizationProof {
            operation_id: auth.operation_id.clone(),
            stage,
            checked_epoch: current_epoch,
            policy_version: auth.policy_version,
            checked_at: now,
        })
    }

    /// Internal atomic check used by [`crate::auth_cache::AuthPartitionedCache`]
    /// to verify that a cache access context is active and non-revoked, returning
    /// `(current_epoch, optional_grant_expires_at)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_cache_access(
        &self,
        principal_id: &PrincipalId,
        acting_bot_id: Option<&BotId>,
        room_id: Option<&RoomId>,
        binding_id: Option<&str>,
        account_ref: &AccountRef,
        grant_id: Option<&str>,
        scopes: &BTreeSet<ServiceScope>,
        audience_scope: Option<DisclosureAudienceScope>,
        policy_version: u64,
        min_fetch_epoch: Option<u64>,
        now: DateTime<Utc>,
    ) -> Result<(u64, Option<DateTime<Utc>>), RevocationReason> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if policy_version == 0 {
            return Err(RevocationReason::InvalidPolicyVersion);
        }
        check_principal_and_version_locked(&state, principal_id, policy_version)?;

        if let Some(b_id) = binding_id {
            if let Some(&revoked_epoch) = state.revoked_bindings.get(b_id) {
                return Err(RevocationReason::ServiceBindingRevoked {
                    binding_id: b_id.to_string(),
                    epoch: revoked_epoch,
                });
            }
            if let Some(tracked) = state.bindings.get(b_id) {
                if &tracked.owner_principal_id != principal_id {
                    return Err(RevocationReason::GrantContextMismatch {
                        grant_id: b_id.to_string(),
                        field: "owner_principal_id".to_string(),
                    });
                }
                if &tracked.account_ref != account_ref {
                    return Err(RevocationReason::GrantContextMismatch {
                        grant_id: b_id.to_string(),
                        field: "account_ref".to_string(),
                    });
                }
            }
        }

        let account_key = (principal_id.as_str().to_string(), account_ref.clone());
        if let Some(&revoked_epoch) = state.disconnected_accounts.get(&account_key) {
            return Err(RevocationReason::AccountDisconnected {
                owner_principal_id: account_key.0,
                account_ref: account_key.1,
                epoch: revoked_epoch,
            });
        }

        if let Some(r_id) = room_id {
            let member_key = (r_id.as_str().to_string(), principal_id.as_str().to_string());
            if let Some(&removed_epoch) = state.removed_room_members.get(&member_key) {
                return Err(RevocationReason::RoomMemberRemoved {
                    room_id: member_key.0,
                    principal_id: member_key.1,
                    epoch: removed_epoch,
                });
            }
            if audience_scope.is_some_and(DisclosureAudienceScope::includes_room_audience) {
                if let (Some(fetch_epoch), Some(&membership_epoch)) = (
                    min_fetch_epoch,
                    state.room_membership_epochs.get(r_id.as_str()),
                ) {
                    if fetch_epoch < membership_epoch {
                        return Err(RevocationReason::StaleAuthorizationEpoch {
                            observed_epoch: fetch_epoch,
                            revoked_at_epoch: membership_epoch,
                        });
                    }
                }
            }
        }

        let mut grant_expires_at = None;
        if let Some(g_id) = grant_id {
            let Some(grant) = state.grants.get(g_id) else {
                return Err(RevocationReason::GrantNotFound {
                    grant_id: g_id.to_string(),
                });
            };
            if &grant.owner_principal_id != principal_id {
                return Err(RevocationReason::GrantContextMismatch {
                    grant_id: g_id.to_string(),
                    field: "owner_principal_id".to_string(),
                });
            }
            if &grant.account_ref != account_ref {
                return Err(RevocationReason::GrantContextMismatch {
                    grant_id: g_id.to_string(),
                    field: "account_ref".to_string(),
                });
            }
            if grant.acting_bot_id.as_ref() != acting_bot_id {
                return Err(RevocationReason::GrantContextMismatch {
                    grant_id: g_id.to_string(),
                    field: "acting_bot_id".to_string(),
                });
            }
            if grant.room_id.as_ref() != room_id {
                return Err(RevocationReason::GrantContextMismatch {
                    grant_id: g_id.to_string(),
                    field: "room_id".to_string(),
                });
            }
            if grant.binding_id.as_deref() != binding_id {
                return Err(RevocationReason::GrantContextMismatch {
                    grant_id: g_id.to_string(),
                    field: "binding_id".to_string(),
                });
            }
            if !scopes.is_subset(&grant.scopes) {
                return Err(RevocationReason::ScopeNotGranted {
                    grant_id: g_id.to_string(),
                });
            }
            match &grant.status {
                GrantStatus::Active => {
                    if now >= grant.expires_at {
                        return Err(RevocationReason::GrantExpired {
                            grant_id: g_id.to_string(),
                            expires_at: grant.expires_at,
                            epoch: state.epoch,
                        });
                    }
                    grant_expires_at = Some(grant.expires_at);
                }
                GrantStatus::Revoked { reason, .. } => return Err(reason.clone()),
                GrantStatus::Expired { epoch } => {
                    return Err(RevocationReason::GrantExpired {
                        grant_id: g_id.to_string(),
                        expires_at: grant.expires_at,
                        epoch: *epoch,
                    });
                }
            }
            if let Some(fetch_epoch) = min_fetch_epoch {
                if fetch_epoch < grant.issued_epoch {
                    return Err(RevocationReason::StaleAuthorizationEpoch {
                        observed_epoch: fetch_epoch,
                        revoked_at_epoch: grant.issued_epoch,
                    });
                }
            }
        }

        if let Some(fetch_epoch) = min_fetch_epoch {
            if fetch_epoch == 0 || fetch_epoch > state.epoch {
                return Err(RevocationReason::StaleAuthorizationEpoch {
                    observed_epoch: fetch_epoch,
                    revoked_at_epoch: state.epoch,
                });
            }
        }

        Ok((state.epoch, grant_expires_at))
    }

    pub(crate) fn register_listener(&self, listener: Weak<dyn RevocationListener>) {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.listeners.retain(|w| w.strong_count() > 0);
        state.listeners.push(listener);
    }

    fn apply_revocation<F>(&self, mutate: F) -> Result<RevocationReceipt, RevocationError>
    where
        F: FnOnce(
            &mut RevocationState,
            u64,
        )
            -> Result<(RevocationEvent, u64, BTreeSet<String>, Vec<String>), RevocationError>,
    {
        let started = Instant::now();
        let _dispatch_guard = self
            .dispatch_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (event, policy_version, invalidated_grants, invalidated_disclosures, live_listeners) = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let next_epoch = state
                .epoch
                .checked_add(1)
                .ok_or(RevocationError::EpochOverflow)?;
            let (event, policy_version, invalidated_grants, invalidated_disclosures) =
                mutate(&mut state, next_epoch)?;
            state.epoch = next_epoch;
            let listeners = collect_live_listeners(&mut state.listeners);
            (
                event,
                policy_version,
                invalidated_grants,
                invalidated_disclosures,
                listeners,
            )
        };

        let mut invalidated_cache_entries = 0usize;
        for listener in live_listeners {
            invalidated_cache_entries = invalidated_cache_entries
                .saturating_add(listener.on_revocation(&event, &invalidated_grants));
        }

        let _ = self.tx.send(event.clone());
        drop(_dispatch_guard);
        let propagation_latency = started.elapsed();

        Ok(RevocationReceipt {
            revocation_epoch: event.epoch(),
            policy_version,
            event,
            invalidated_grant_ids: invalidated_grants.into_iter().collect(),
            invalidated_disclosure_ids: invalidated_disclosures,
            invalidated_cache_entries,
            propagation_latency,
        })
    }
}

fn check_principal_and_version_fields(
    current_epoch: u64,
    revoked_principals: &HashMap<String, u64>,
    min_policy_versions: &HashMap<String, u64>,
    principal_id: &PrincipalId,
    policy_version: u64,
) -> Result<(), RevocationReason> {
    let principal_str = principal_id.as_str();
    if let Some(&epoch) = revoked_principals.get(principal_str) {
        return Err(RevocationReason::PrincipalRevoked {
            principal_id: principal_str.to_string(),
            epoch,
        });
    }
    if let Some(&min_active) = min_policy_versions.get(principal_str) {
        if policy_version < min_active {
            return Err(RevocationReason::PolicyVersionSuperseded {
                principal_id: principal_str.to_string(),
                policy_version,
                min_active_policy_version: min_active,
                epoch: current_epoch,
            });
        }
    }
    Ok(())
}

fn check_principal_and_version_locked(
    state: &RevocationState,
    principal_id: &PrincipalId,
    policy_version: u64,
) -> Result<(), RevocationReason> {
    check_principal_and_version_fields(
        state.epoch,
        &state.revoked_principals,
        &state.min_policy_versions,
        principal_id,
        policy_version,
    )
}

fn check_grant_for_work_locked(
    state: &RevocationState,
    grant_id: &str,
    normalized_binding_id: Option<&str>,
    auth: &WorkAuthorization,
    now: DateTime<Utc>,
) -> Result<(), RevocationReason> {
    let Some(grant) = state.grants.get(grant_id) else {
        return Err(RevocationReason::GrantNotFound {
            grant_id: grant_id.to_string(),
        });
    };
    if grant.owner_principal_id != auth.owner_principal_id {
        return Err(RevocationReason::GrantContextMismatch {
            grant_id: grant_id.to_string(),
            field: "owner_principal_id".to_string(),
        });
    }
    if grant.acting_bot_id != auth.acting_bot_id {
        return Err(RevocationReason::GrantContextMismatch {
            grant_id: grant_id.to_string(),
            field: "acting_bot_id".to_string(),
        });
    }
    if grant.room_id != auth.room_id {
        return Err(RevocationReason::GrantContextMismatch {
            grant_id: grant_id.to_string(),
            field: "room_id".to_string(),
        });
    }
    if let Some(req_binding) = normalized_binding_id {
        if grant.binding_id.as_deref() != Some(req_binding) {
            return Err(RevocationReason::GrantContextMismatch {
                grant_id: grant_id.to_string(),
                field: "binding_id".to_string(),
            });
        }
    }
    if let Some(ref grant_binding) = grant.binding_id {
        if let Some(&epoch) = state.revoked_bindings.get(grant_binding) {
            return Err(RevocationReason::ServiceBindingRevoked {
                binding_id: grant_binding.clone(),
                epoch,
            });
        }
    }
    if let Some(ref req_acct) = auth.account_ref {
        if req_acct != &grant.account_ref {
            return Err(RevocationReason::GrantContextMismatch {
                grant_id: grant_id.to_string(),
                field: "account_ref".to_string(),
            });
        }
    }
    let account_key = (
        grant.owner_principal_id.as_str().to_string(),
        grant.account_ref.clone(),
    );
    if let Some(&epoch) = state.disconnected_accounts.get(&account_key) {
        return Err(RevocationReason::AccountDisconnected {
            owner_principal_id: account_key.0,
            account_ref: account_key.1,
            epoch,
        });
    }
    if auth.required_scopes.is_empty() || !auth.required_scopes.is_subset(&grant.scopes) {
        return Err(RevocationReason::ScopeNotGranted {
            grant_id: grant_id.to_string(),
        });
    }
    if let Some(&min_active) = state
        .min_policy_versions
        .get(grant.owner_principal_id.as_str())
    {
        if grant.policy_version < min_active {
            return Err(RevocationReason::PolicyVersionSuperseded {
                principal_id: grant.owner_principal_id.as_str().to_string(),
                policy_version: grant.policy_version,
                min_active_policy_version: min_active,
                epoch: state.epoch,
            });
        }
    }
    match &grant.status {
        GrantStatus::Active => {
            if now >= grant.expires_at {
                Err(RevocationReason::GrantExpired {
                    grant_id: grant_id.to_string(),
                    expires_at: grant.expires_at,
                    epoch: state.epoch,
                })
            } else {
                Ok(())
            }
        }
        GrantStatus::Revoked { reason, .. } => Err(reason.clone()),
        GrantStatus::Expired { epoch } => Err(RevocationReason::GrantExpired {
            grant_id: grant_id.to_string(),
            expires_at: grant.expires_at,
            epoch: *epoch,
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn check_disclosure_dependencies_fields(
    current_epoch: u64,
    revoked_principals: &HashMap<String, u64>,
    min_policy_versions: &HashMap<String, u64>,
    revoked_bindings: &HashMap<String, u64>,
    disconnected_accounts: &HashMap<(String, AccountRef), u64>,
    removed_room_members: &HashMap<(String, String), u64>,
    room_membership_epochs: &HashMap<String, u64>,
    grants: &BTreeMap<String, AuthorizationGrant>,
    disclosure: &PendingDisclosure,
    now: DateTime<Utc>,
) -> Result<(), RevocationReason> {
    check_principal_and_version_fields(
        current_epoch,
        revoked_principals,
        min_policy_versions,
        &disclosure.owner_principal_id,
        disclosure.policy_version,
    )?;
    if let Some(ref b_id) = disclosure.source_binding_id {
        if let Some(&epoch) = revoked_bindings.get(b_id) {
            return Err(RevocationReason::ServiceBindingRevoked {
                binding_id: b_id.clone(),
                epoch,
            });
        }
    }
    if let Some(ref acct) = disclosure.account_ref {
        let key = (
            disclosure.owner_principal_id.as_str().to_string(),
            acct.clone(),
        );
        if let Some(&epoch) = disconnected_accounts.get(&key) {
            return Err(RevocationReason::AccountDisconnected {
                owner_principal_id: key.0,
                account_ref: key.1,
                epoch,
            });
        }
    }
    let member_key = (
        disclosure.destination_room_id.as_str().to_string(),
        disclosure.owner_principal_id.as_str().to_string(),
    );
    if let Some(&epoch) = removed_room_members.get(&member_key) {
        return Err(RevocationReason::RoomMemberRemoved {
            room_id: member_key.0,
            principal_id: member_key.1,
            epoch,
        });
    }
    if disclosure.audience_scope.includes_room_audience() {
        if let Some(&membership_epoch) =
            room_membership_epochs.get(disclosure.destination_room_id.as_str())
        {
            if membership_epoch > disclosure.issued_epoch {
                return Err(RevocationReason::DisclosureAudienceChanged {
                    disclosure_id: disclosure.disclosure_id.clone(),
                });
            }
        }
    }
    if let Some(ref g_id) = disclosure.source_grant_id {
        let Some(grant) = grants.get(g_id) else {
            return Err(RevocationReason::GrantNotFound {
                grant_id: g_id.clone(),
            });
        };
        match &grant.status {
            GrantStatus::Active => {
                if now >= grant.expires_at {
                    return Err(RevocationReason::GrantExpired {
                        grant_id: g_id.clone(),
                        expires_at: grant.expires_at,
                        epoch: current_epoch,
                    });
                }
            }
            GrantStatus::Revoked { reason, .. } => return Err(reason.clone()),
            GrantStatus::Expired { epoch } => {
                return Err(RevocationReason::GrantExpired {
                    grant_id: g_id.clone(),
                    expires_at: grant.expires_at,
                    epoch: *epoch,
                });
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_disclosure_delivery_fields(
    current_epoch: u64,
    revoked_principals: &HashMap<String, u64>,
    min_policy_versions: &HashMap<String, u64>,
    revoked_bindings: &HashMap<String, u64>,
    disconnected_accounts: &HashMap<(String, AccountRef), u64>,
    removed_room_members: &HashMap<(String, String), u64>,
    room_membership_epochs: &HashMap<String, u64>,
    grants: &BTreeMap<String, AuthorizationGrant>,
    disclosure: &PendingDisclosure,
    owner_principal_id: &PrincipalId,
    expected_room_id: Option<&RoomId>,
    expected_content_sha256: Option<&str>,
    expected_audience_scope: Option<DisclosureAudienceScope>,
    now: DateTime<Utc>,
) -> Result<(), RevocationReason> {
    if &disclosure.owner_principal_id != owner_principal_id {
        return Err(RevocationReason::DisclosureOwnerMismatch {
            disclosure_id: disclosure.disclosure_id.clone(),
        });
    }
    match &disclosure.status {
        DisclosureStatus::Approved { .. } => {}
        DisclosureStatus::Invalidated { epoch, .. } => {
            return Err(RevocationReason::DisclosureInvalidated {
                disclosure_id: disclosure.disclosure_id.clone(),
                epoch: *epoch,
            });
        }
        DisclosureStatus::Expired { .. } => {
            return Err(RevocationReason::DisclosureExpired {
                disclosure_id: disclosure.disclosure_id.clone(),
                expires_at: disclosure.expires_at,
            });
        }
        DisclosureStatus::Pending | DisclosureStatus::Consumed { .. } => {
            return Err(RevocationReason::DisclosureNotApproved {
                disclosure_id: disclosure.disclosure_id.clone(),
            });
        }
    }
    if now >= disclosure.expires_at {
        return Err(RevocationReason::DisclosureExpired {
            disclosure_id: disclosure.disclosure_id.clone(),
            expires_at: disclosure.expires_at,
        });
    }
    if let Some(expected_room) = expected_room_id {
        if &disclosure.destination_room_id != expected_room {
            return Err(RevocationReason::DisclosureAudienceChanged {
                disclosure_id: disclosure.disclosure_id.clone(),
            });
        }
    }
    if let Some(expected_digest) = expected_content_sha256 {
        if disclosure.content_sha256 != expected_digest {
            return Err(RevocationReason::DisclosureContentChanged {
                disclosure_id: disclosure.disclosure_id.clone(),
            });
        }
    }
    if let Some(expected_audience) = expected_audience_scope {
        if disclosure.audience_scope != expected_audience {
            return Err(RevocationReason::DisclosureAudienceChanged {
                disclosure_id: disclosure.disclosure_id.clone(),
            });
        }
    }
    check_disclosure_dependencies_fields(
        current_epoch,
        revoked_principals,
        min_policy_versions,
        revoked_bindings,
        disconnected_accounts,
        removed_room_members,
        room_membership_epochs,
        grants,
        disclosure,
        now,
    )
}

fn invalidate_grants_matching(
    state: &mut RevocationState,
    epoch: u64,
    reason: &RevocationReason,
    mut predicate: impl FnMut(&AuthorizationGrant) -> bool,
) -> BTreeSet<String> {
    let mut invalidated = BTreeSet::new();
    for grant in state.grants.values_mut() {
        if matches!(grant.status, GrantStatus::Active) && predicate(grant) {
            grant.status = GrantStatus::Revoked {
                epoch,
                reason: reason.clone(),
            };
            invalidated.insert(grant.grant_id.clone());
        }
    }
    invalidated
}

fn invalidate_disclosures_matching(
    state: &mut RevocationState,
    epoch: u64,
    reason: &RevocationReason,
    mut predicate: impl FnMut(&PendingDisclosure) -> bool,
) -> Vec<String> {
    let mut invalidated = Vec::new();
    for disclosure in state.disclosures.values_mut() {
        let is_live = matches!(
            disclosure.status,
            DisclosureStatus::Pending | DisclosureStatus::Approved { .. }
        );
        if is_live && predicate(disclosure) {
            disclosure.status = DisclosureStatus::Invalidated {
                epoch,
                reason: reason.clone(),
            };
            invalidated.push(disclosure.disclosure_id.clone());
        }
    }
    invalidated
}

fn collect_live_listeners(
    listeners: &mut Vec<Weak<dyn RevocationListener>>,
) -> Vec<Arc<dyn RevocationListener>> {
    let mut live = Vec::with_capacity(listeners.len());
    listeners.retain(|weak| match weak.upgrade() {
        Some(strong) => {
            live.push(strong);
            true
        }
        None => false,
    });
    live
}

pub(crate) fn validate_prefixed_identifier(
    raw: &str,
    field: &'static str,
) -> Result<String, RevocationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_IDENTIFIER_LEN {
        return Err(RevocationError::InvalidIdentifier {
            field,
            reason: "identifier must be 1..=128 ASCII characters",
        });
    }
    if trimmed.contains("..") {
        return Err(RevocationError::InvalidIdentifier {
            field,
            reason: "identifier must not contain '..'",
        });
    }
    let Some((prefix, rest)) = trimmed.split_once('_') else {
        return Err(RevocationError::InvalidIdentifier {
            field,
            reason: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        });
    };
    let prefix_ok = prefix
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase())
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let rest_ok = rest
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && rest.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    if !prefix_ok || !rest_ok {
        return Err(RevocationError::InvalidIdentifier {
            field,
            reason: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        });
    }
    if contains_sensitive_marker(trimmed) {
        return Err(RevocationError::InvalidIdentifier {
            field,
            reason: "identifier must not contain credential-shaped markers",
        });
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_sha256_hex(raw: &str) -> Result<(), RevocationError> {
    if raw.len() != SHA256_HEX_LEN || !raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(RevocationError::InvalidContentDigest);
    }
    Ok(())
}
