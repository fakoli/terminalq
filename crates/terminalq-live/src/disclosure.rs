//! Separate read-vs-disclosure authorization barrier, `disclosure_proposals` v6
//! SQLite verifier seam, `RevocationBus` mid-run revocation enforcement, and
//! versioned live mandate re-briefing history (PRD R011 / R012 / D006).
//!
//! Guarantees:
//! - Private `ServiceBinding` portfolio findings (produced by `VIGIL` or
//!   synthesized into `ATLAS`) remain strictly owner-visible (`OwnerOnly`)
//!   until an invocation-bound `04-memory-services` disclosure approval matches
//!   the exact summary, SHA-256 content digest, audience scope, destination
//!   room, source binding, source run, owner principal, and active policy
//!   version.
//! - Revoking a `ServiceBinding`, disconnecting an account, removing a room
//!   member, revoking a principal, expiring a grant, or advancing
//!   `policy_version` on `terminalq-runtime`'s [`RuntimeRevocationBus`] (or the
//!   live adapter cache [`LiveCacheRevocationBus`]) blocks subsequent provider
//!   calls, cache reuse, and publication immediately.
//! - Live mandate re-briefing reuses verified fresh non-revoked cached
//!   [`EvidenceEnvelope`] observations while preserving all prior briefing
//!   versions verbatim (`status: Superseded`, monotonic `version`,
//!   `supersedes: Some(prior_briefing_id)`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::ServiceScope;
use terminalq_domain::room::RoomId;
use terminalq_finance::MandateConfig;
use terminalq_runtime::revocation_bus::{
    AccountRef, DisclosureAudienceScope, ReauthorizationDenied, ReauthorizationProof,
    ReauthorizationStage, RevocationBus as RuntimeRevocationBus,
    RevocationReason as RuntimeRevocationReason, WorkAuthorization,
};
use thiserror::Error;

use crate::adapters::{EvidenceEnvelope, EvidenceFreshnessStatus};
use crate::cache::{
    AdapterCacheKey, RevocationBus as LiveCacheRevocationBus,
    RevocationReason as LiveCacheRevocationReason,
};
use crate::portfolio_ingest::hex_lower;
use crate::prompts::{DispatchDraft, LedeDraft};

/// Object-safe boxed future returned by [`DisclosureVerifier`].
pub type DisclosureFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Computes the canonical 64-character lowercase SHA-256 digest of a proposed
/// disclosure summary (`disclosure_proposals.content_sha256`).
pub fn compute_disclosure_content_sha256(proposed_summary: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(proposed_summary.as_bytes());
    hex_lower(&hasher.finalize())
}

/// Effective publication visibility of a live Night Wire finding or briefing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationVisibility {
    /// Private portfolio findings remain visible only to the owning human
    /// principal until explicit invocation-bound disclosure approval succeeds.
    OwnerOnly,
    /// Finding is authorized for publication to the target room audience.
    RoomPublished,
}

/// Exact invocation-bound disclosure approval verification request passed to
/// [`DisclosureVerifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisclosureCheckRequest {
    pub disclosure_id: String,
    pub owner_principal_id: PrincipalId,
    pub requester_bot_id: BotId,
    pub source_binding_id: String,
    pub source_run_id: String,
    pub destination_room_id: RoomId,
    pub audience_scope: DisclosureAudienceScope,
    pub proposed_summary: String,
    pub content_sha256: String,
    pub policy_version: u64,
    pub now: DateTime<Utc>,
}

/// Provenance proof returned when an invocation-bound disclosure approval
/// matches exact summary, digest, audience, room, binding, and invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedDisclosureApproval {
    pub disclosure_id: String,
    pub decider_principal_id: String,
    pub approved_policy_version: u64,
    pub audience_scope: DisclosureAudienceScope,
    pub content_sha256: String,
    pub source_run_id: String,
    pub verified_at: DateTime<Utc>,
}

/// Fail-closed reason why a disclosure proposal did not authorize room
/// publication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum DisclosureDenial {
    #[error("disclosure proposal {disclosure_id:?} was not found")]
    NotFound { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} is not approved (status={status:?})")]
    NotApproved {
        disclosure_id: String,
        status: String,
    },

    #[error("disclosure proposal {disclosure_id:?} did not acknowledge non-recallable notice")]
    NonRecallableNotAcknowledged { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} decider does not match owning human principal")]
    DeciderNotOwner { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} owner does not match")]
    OwnerMismatch { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} requester bot does not match")]
    RequesterBotMismatch { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} source_binding_id does not match")]
    SourceBindingMismatch { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} is bound to a different invocation run_id")]
    InvocationMismatch { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} destination room does not match")]
    DestinationRoomMismatch { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} audience scope does not match")]
    AudienceMismatch { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} summary text or SHA-256 digest does not match")]
    SummaryOrDigestMismatch { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} policy version does not match active policy")]
    PolicyVersionMismatch { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} expired before publication")]
    Expired { disclosure_id: String },

    #[error("disclosure proposal {disclosure_id:?} was already consumed by an earlier publication")]
    AlreadyConsumed { disclosure_id: String },

    #[error("source service binding {binding_id:?} is revoked or inactive")]
    ServiceBindingRevoked { binding_id: String },

    #[error("disclosure storage verification failed: {detail}")]
    StorageError { detail: String },
}

/// Injectable verification seam for `terminalq-store`'s `disclosure_proposals`
/// v6 table (PRD R012 / D006).
pub trait DisclosureVerifier: Send + Sync {
    /// Verifies that an explicit owner-approved, single-use, invocation-bound
    /// disclosure proposal matches the exact summary, content SHA-256,
    /// audience, room, binding, run, and policy version, and marks it consumed.
    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>>;
}

/// Fail-closed default [`DisclosureVerifier`] that denies all room disclosures,
/// keeping private portfolio findings strictly owner-visible until a real store
/// or custom verifier is configured.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyAllDisclosureVerifier;

impl DisclosureVerifier for DenyAllDisclosureVerifier {
    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        let disclosure_id = request.disclosure_id.clone();
        Box::pin(async move { Err(DisclosureDenial::NotFound { disclosure_id }) })
    }
}

/// Production [`DisclosureVerifier`] wired directly against `terminalq-store`'s
/// v6 `disclosure_proposals` and `service_bindings` SQLite tables.
///
/// Enforces single-use consumption in-process (respecting the v6 SQLite trigger
/// that keeps `'approved'` rows immutable) and verifies exact invocation
/// binding (`source_run_id`), summary equality, SHA-256 digest equality,
/// audience scope, destination room, human owner decision, non-recallable
/// acknowledgement, expiry, active `service_bindings.status == 'active'`, and
/// active `policy_version`.
#[derive(Debug)]
pub struct SqliteDisclosureVerifier {
    pool: SqlitePool,
    consumed: Mutex<HashSet<String>>,
}

impl SqliteDisclosureVerifier {
    /// Creates a verifier backed by a migrated v6 `terminalq-store` SQLite pool.
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            consumed: Mutex::new(HashSet::new()),
        }
    }
}

impl DisclosureVerifier for SqliteDisclosureVerifier {
    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        Box::pin(async move {
            let expected_digest = compute_disclosure_content_sha256(&request.proposed_summary);
            if expected_digest != request.content_sha256 {
                return Err(DisclosureDenial::SummaryOrDigestMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }

            {
                let consumed = self
                    .consumed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if consumed.contains(&request.disclosure_id) {
                    return Err(DisclosureDenial::AlreadyConsumed {
                        disclosure_id: request.disclosure_id.clone(),
                    });
                }
            }

            let row = sqlx::query(
                "SELECT
                    owner_principal_id,
                    requester_bot_id,
                    source_binding_id,
                    source_run_id,
                    destination_room_id,
                    audience_scope,
                    proposed_summary,
                    content_sha256,
                    policy_version,
                    status,
                    expires_at,
                    decider_principal_id,
                    decision,
                    decision_policy_version,
                    non_recallable_acknowledged,
                    published_contribution_id
                 FROM disclosure_proposals
                 WHERE disclosure_id = ?",
            )
            .bind(&request.disclosure_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|err| DisclosureDenial::StorageError {
                detail: err.to_string(),
            })?;

            let Some(row) = row else {
                return Err(DisclosureDenial::NotFound {
                    disclosure_id: request.disclosure_id.clone(),
                });
            };

            let owner_principal_id: String = row.get("owner_principal_id");
            let requester_bot_id: String = row.get("requester_bot_id");
            let source_binding_id: Option<String> = row.get("source_binding_id");
            let source_run_id: String = row.get("source_run_id");
            let destination_room_id: String = row.get("destination_room_id");
            let audience_scope: String = row.get("audience_scope");
            let proposed_summary: String = row.get("proposed_summary");
            let content_sha256: String = row.get("content_sha256");
            let policy_version: i64 = row.get("policy_version");
            let status: String = row.get("status");
            let expires_at_raw: String = row.get("expires_at");
            let decider_principal_id: Option<String> = row.get("decider_principal_id");
            let decision: Option<String> = row.get("decision");
            let decision_policy_version: Option<i64> = row.get("decision_policy_version");
            let non_recallable_acknowledged: i64 = row.get("non_recallable_acknowledged");
            let published_contribution_id: Option<String> = row.get("published_contribution_id");

            if status != "approved" || decision.as_deref() != Some("approve_once") {
                return Err(DisclosureDenial::NotApproved {
                    disclosure_id: request.disclosure_id.clone(),
                    status,
                });
            }
            if published_contribution_id.is_some() {
                return Err(DisclosureDenial::AlreadyConsumed {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if non_recallable_acknowledged != 1 {
                return Err(DisclosureDenial::NonRecallableNotAcknowledged {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if owner_principal_id != request.owner_principal_id.as_str() {
                return Err(DisclosureDenial::OwnerMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            let Some(decider) = decider_principal_id else {
                return Err(DisclosureDenial::DeciderNotOwner {
                    disclosure_id: request.disclosure_id.clone(),
                });
            };
            if decider != owner_principal_id {
                return Err(DisclosureDenial::DeciderNotOwner {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if requester_bot_id != request.requester_bot_id.as_str() {
                return Err(DisclosureDenial::RequesterBotMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if source_binding_id.as_deref() != Some(request.source_binding_id.as_str()) {
                return Err(DisclosureDenial::SourceBindingMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if source_run_id != request.source_run_id {
                return Err(DisclosureDenial::InvocationMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if destination_room_id != request.destination_room_id.as_str() {
                return Err(DisclosureDenial::DestinationRoomMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if audience_scope != request.audience_scope.as_str() {
                return Err(DisclosureDenial::AudienceMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if proposed_summary != request.proposed_summary
                || content_sha256 != request.content_sha256
            {
                return Err(DisclosureDenial::SummaryOrDigestMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            let expected_pv = i64::try_from(request.policy_version).unwrap_or(i64::MAX);
            if policy_version != expected_pv || decision_policy_version != Some(expected_pv) {
                return Err(DisclosureDenial::PolicyVersionMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            let expires_at = DateTime::parse_from_rfc3339(&expires_at_raw)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(|_| DisclosureDenial::StorageError {
                    detail: "disclosure_proposals.expires_at is not valid RFC3339".to_string(),
                })?;
            if request.now >= expires_at {
                return Err(DisclosureDenial::Expired {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }

            // Confirm the referenced ServiceBinding is still connected and active in SQLite.
            let binding_row = sqlx::query(
                "SELECT status, vault_status, owner_principal_id, expires_at
                 FROM service_bindings
                 WHERE binding_id = ?",
            )
            .bind(&request.source_binding_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|err| DisclosureDenial::StorageError {
                detail: err.to_string(),
            })?;
            let Some(b_row) = binding_row else {
                return Err(DisclosureDenial::ServiceBindingRevoked {
                    binding_id: request.source_binding_id.clone(),
                });
            };
            let b_status: String = b_row.get("status");
            let b_vault_status: String = b_row.get("vault_status");
            let b_owner: String = b_row.get("owner_principal_id");
            let b_expires_at: Option<String> = b_row.get("expires_at");
            let binding_expired = match b_expires_at {
                Some(raw) => DateTime::parse_from_rfc3339(&raw)
                    .map(|dt| request.now >= dt.with_timezone(&Utc))
                    .unwrap_or(true),
                None => false,
            };
            if b_status != "connected"
                || b_vault_status != "available"
                || b_owner != request.owner_principal_id.as_str()
                || binding_expired
            {
                return Err(DisclosureDenial::ServiceBindingRevoked {
                    binding_id: request.source_binding_id.clone(),
                });
            }

            // Atomically mark single-use consumption.
            let mut consumed = self
                .consumed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !consumed.insert(request.disclosure_id.clone()) {
                return Err(DisclosureDenial::AlreadyConsumed {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }

            Ok(VerifiedDisclosureApproval {
                disclosure_id: request.disclosure_id.clone(),
                decider_principal_id: decider,
                approved_policy_version: request.policy_version,
                audience_scope: request.audience_scope,
                content_sha256,
                source_run_id,
                verified_at: request.now,
            })
        })
    }
}

/// Stored record inside [`InMemoryDisclosureVerifier`] mirroring the exact
/// `disclosure_proposals` v6 contract for offline unit and integration tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InMemoryDisclosureRecord {
    pub disclosure_id: String,
    pub owner_principal_id: PrincipalId,
    pub requester_bot_id: BotId,
    pub source_binding_id: String,
    pub source_run_id: String,
    pub destination_room_id: RoomId,
    pub audience_scope: DisclosureAudienceScope,
    pub proposed_summary: String,
    pub content_sha256: String,
    pub policy_version: u64,
    pub approved: bool,
    pub non_recallable_acknowledged: bool,
    pub decider_principal_id: Option<PrincipalId>,
    pub expires_at: DateTime<Utc>,
    pub consumed: bool,
}

/// Injectable in-memory [`DisclosureVerifier`] enforcing the exact same
/// single-use invocation, summary, SHA-256, audience, and expiry invariants as
/// [`SqliteDisclosureVerifier`].
#[derive(Debug, Default)]
pub struct InMemoryDisclosureVerifier {
    records: RwLock<HashMap<String, InMemoryDisclosureRecord>>,
}

impl InMemoryDisclosureVerifier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, record: InMemoryDisclosureRecord) {
        self.records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(record.disclosure_id.clone(), record);
    }
}

impl DisclosureVerifier for InMemoryDisclosureVerifier {
    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        Box::pin(async move {
            let expected_digest = compute_disclosure_content_sha256(&request.proposed_summary);
            if expected_digest != request.content_sha256 {
                return Err(DisclosureDenial::SummaryOrDigestMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }

            let mut guard = self
                .records
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(rec) = guard.get_mut(&request.disclosure_id) else {
                return Err(DisclosureDenial::NotFound {
                    disclosure_id: request.disclosure_id.clone(),
                });
            };
            if !rec.approved {
                return Err(DisclosureDenial::NotApproved {
                    disclosure_id: request.disclosure_id.clone(),
                    status: "pending".to_string(),
                });
            }
            if rec.consumed {
                return Err(DisclosureDenial::AlreadyConsumed {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if !rec.non_recallable_acknowledged {
                return Err(DisclosureDenial::NonRecallableNotAcknowledged {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if rec.owner_principal_id != request.owner_principal_id {
                return Err(DisclosureDenial::OwnerMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            let Some(decider) = &rec.decider_principal_id else {
                return Err(DisclosureDenial::DeciderNotOwner {
                    disclosure_id: request.disclosure_id.clone(),
                });
            };
            if decider != &rec.owner_principal_id {
                return Err(DisclosureDenial::DeciderNotOwner {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if rec.requester_bot_id != request.requester_bot_id {
                return Err(DisclosureDenial::RequesterBotMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if rec.source_binding_id != request.source_binding_id {
                return Err(DisclosureDenial::SourceBindingMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if rec.source_run_id != request.source_run_id {
                return Err(DisclosureDenial::InvocationMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if rec.destination_room_id != request.destination_room_id {
                return Err(DisclosureDenial::DestinationRoomMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if rec.audience_scope != request.audience_scope {
                return Err(DisclosureDenial::AudienceMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if rec.proposed_summary != request.proposed_summary
                || rec.content_sha256 != request.content_sha256
            {
                return Err(DisclosureDenial::SummaryOrDigestMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if rec.policy_version != request.policy_version {
                return Err(DisclosureDenial::PolicyVersionMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            if request.now >= rec.expires_at {
                return Err(DisclosureDenial::Expired {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }

            rec.consumed = true;
            Ok(VerifiedDisclosureApproval {
                disclosure_id: rec.disclosure_id.clone(),
                decider_principal_id: decider.as_str().to_string(),
                approved_policy_version: rec.policy_version,
                audience_scope: rec.audience_scope,
                content_sha256: rec.content_sha256.clone(),
                source_run_id: rec.source_run_id.clone(),
                verified_at: request.now,
            })
        })
    }
}

/// Structured owner-actionable disclosure proposal payload emitted whenever a
/// private-portfolio finding is held at [`PublicationVisibility::OwnerOnly`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDisclosureRequirement {
    pub owner_principal_id: String,
    pub requester_bot_id: String,
    pub source_binding_id: String,
    pub source_run_id: String,
    pub destination_room_id: String,
    pub target_audience_scope: DisclosureAudienceScope,
    pub proposed_summary: String,
    pub content_sha256: String,
    pub policy_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial_reason: Option<DisclosureDenial>,
}

/// Decision returned by [`DisclosureBarrier::evaluate_publication`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisclosureGateOutcome {
    /// Authorized for publication to the room (with `Some(approval)` when
    /// private portfolio data was disclosed, or `None` for non-private runs).
    RoomPublished {
        approval: Option<VerifiedDisclosureApproval>,
    },
    /// Kept strictly owner-visible because private portfolio findings lack a
    /// matching invocation-bound room disclosure approval.
    OwnerVisibleOnly {
        requirement: PendingDisclosureRequirement,
    },
    /// Blocked immediately due to mid-run or pre-run revocation on
    /// `RevocationBus`.
    BlockedByRevocation {
        stage: ReauthorizationStage,
        reason: RuntimeRevocationReason,
    },
}

/// Context passed into [`DisclosureBarrier`] revocation and publication checks.
#[derive(Debug, Clone)]
pub struct LiveAccessContext {
    pub operation_id: String,
    pub owner_principal_id: PrincipalId,
    pub acting_bot_id: BotId,
    pub room_id: RoomId,
    pub service_binding_id: Option<String>,
    pub account_ref: Option<AccountRef>,
    pub grant_id: Option<String>,
    pub required_scopes: BTreeSet<ServiceScope>,
    pub policy_version: u64,
    pub enqueued_epoch: u64,
    pub now: DateTime<Utc>,
}

/// Combined revocation and read-vs-disclosure consent barrier enforced across
/// live Night Wire orchestration (PRD R012 / D006).
pub struct DisclosureBarrier {
    runtime_bus: Arc<RuntimeRevocationBus>,
    live_cache_bus: Option<Arc<LiveCacheRevocationBus>>,
    verifier: Arc<dyn DisclosureVerifier>,
}

impl fmt::Debug for DisclosureBarrier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DisclosureBarrier")
            .field("runtime_epoch", &self.runtime_bus.epoch())
            .field("has_live_cache_bus", &self.live_cache_bus.is_some())
            .finish()
    }
}

impl DisclosureBarrier {
    /// Constructs a barrier backed by `terminalq-runtime`'s [`RuntimeRevocationBus`]
    /// and an injectable [`DisclosureVerifier`].
    pub fn new(
        runtime_bus: Arc<RuntimeRevocationBus>,
        verifier: Arc<dyn DisclosureVerifier>,
    ) -> Self {
        Self {
            runtime_bus,
            live_cache_bus: None,
            verifier,
        }
    }

    /// Attaches `terminalq-live`'s adapter cache [`LiveCacheRevocationBus`] so
    /// revocations on either bus immediately block execution, cache reuse, and
    /// publication.
    pub fn with_live_cache_bus(mut self, cache_bus: Arc<LiveCacheRevocationBus>) -> Self {
        self.live_cache_bus = Some(cache_bus);
        self
    }

    /// Returns a handle to the underlying `terminalq-runtime` [`RuntimeRevocationBus`].
    pub fn runtime_revocation_bus(&self) -> &Arc<RuntimeRevocationBus> {
        &self.runtime_bus
    }

    /// Returns the optionally attached live adapter cache [`LiveCacheRevocationBus`].
    pub fn live_cache_revocation_bus(&self) -> Option<&Arc<LiveCacheRevocationBus>> {
        self.live_cache_bus.as_ref()
    }

    /// Runs the [`ReauthorizationStage::PreExecution`] revocation check across
    /// both `terminalq-runtime` and `terminalq-live` revocation buses.
    pub fn check_pre_execution(
        &self,
        ctx: &LiveAccessContext,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        self.check_stage(ctx, ReauthorizationStage::PreExecution)
    }

    /// Runs the [`ReauthorizationStage::PreDelivery`] revocation check before
    /// emitting specialist or Chief results.
    pub fn check_pre_delivery(
        &self,
        ctx: &LiveAccessContext,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        self.check_stage(ctx, ReauthorizationStage::PreDelivery)
    }

    /// Runs the [`ReauthorizationStage::PrePersistence`] revocation check before
    /// recording briefing history or cache reuse.
    pub fn check_pre_persistence(
        &self,
        ctx: &LiveAccessContext,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        self.check_stage(ctx, ReauthorizationStage::PrePersistence)
    }

    fn check_stage(
        &self,
        ctx: &LiveAccessContext,
        stage: ReauthorizationStage,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        // 1. Check live adapter cache revocation bus if attached.
        if let Some(cache_bus) = &self.live_cache_bus {
            let probe_key = AdapterCacheKey::new(
                &ctx.owner_principal_id,
                ctx.service_binding_id.clone(),
                ctx.policy_version,
                "live_night_wire",
                "revocation_probe",
            )
            .map_err(|_| ReauthorizationDenied {
                operation_id: ctx.operation_id.clone(),
                stage,
                reason: RuntimeRevocationReason::InvalidIdentifier {
                    field: "service_binding_id".to_string(),
                },
                current_epoch: self.runtime_bus.epoch(),
                checked_at: ctx.now,
            })?;

            if let Err(live_reason) = cache_bus.check_key(&probe_key) {
                return Err(ReauthorizationDenied {
                    operation_id: ctx.operation_id.clone(),
                    stage,
                    reason: map_live_cache_revocation(live_reason),
                    current_epoch: self.runtime_bus.epoch(),
                    checked_at: ctx.now,
                });
            }
        }

        // 2. Check terminalq-runtime's monotonic RevocationBus.
        let work_auth = WorkAuthorization {
            operation_id: ctx.operation_id.clone(),
            owner_principal_id: ctx.owner_principal_id.clone(),
            acting_bot_id: Some(ctx.acting_bot_id.clone()),
            room_id: Some(ctx.room_id.clone()),
            binding_id: ctx.service_binding_id.clone(),
            account_ref: ctx.account_ref.clone(),
            grant_id: ctx.grant_id.clone(),
            required_scopes: ctx.required_scopes.clone(),
            disclosure_id: None,
            expected_content_sha256: None,
            expected_audience_scope: None,
            policy_version: ctx.policy_version,
            enqueued_epoch: ctx.enqueued_epoch,
        };

        match stage {
            ReauthorizationStage::PreExecution => self
                .runtime_bus
                .reauthorize_pre_execution(&work_auth, ctx.now),
            ReauthorizationStage::PreDelivery => self
                .runtime_bus
                .reauthorize_pre_delivery(&work_auth, ctx.now),
            ReauthorizationStage::PrePersistence => self
                .runtime_bus
                .reauthorize_pre_persistence(&work_auth, ctx.now),
        }
    }

    /// Evaluates separate read-vs-disclosure authorization before publishing a
    /// live Night Wire briefing or private specialist finding.
    ///
    /// - Any revocation on [`RuntimeRevocationBus`] or [`LiveCacheRevocationBus`]
    ///   immediately returns [`DisclosureGateOutcome::BlockedByRevocation`].
    /// - Findings not derived from a private `ServiceBinding` (`contains_private_portfolio == false`)
    ///   proceed to [`DisclosureGateOutcome::RoomPublished`] once non-revoked.
    /// - Findings derived from a private `ServiceBinding` remain strictly
    ///   [`DisclosureGateOutcome::OwnerVisibleOnly`] unless:
    ///   1. `target_audience` includes room participants AND
    ///   2. `disclosure_id` is supplied AND
    ///   3. [`DisclosureVerifier::verify_and_consume_approval`] confirms exact
    ///      invocation, summary, SHA-256 digest, audience, room, binding, owner,
    ///      and policy version AND
    ///   4. A final `PrePersistence` revocation re-check succeeds.
    #[allow(clippy::too_many_arguments)]
    pub async fn evaluate_publication(
        &self,
        ctx: &LiveAccessContext,
        contains_private_portfolio: bool,
        source_run_id: &str,
        proposed_summary: &str,
        target_audience: DisclosureAudienceScope,
        disclosure_id: Option<&str>,
    ) -> DisclosureGateOutcome {
        // Step 1: Immediate revocation reauthorization before any delivery/publication.
        if let Err(denied) = self.check_pre_delivery(ctx) {
            return DisclosureGateOutcome::BlockedByRevocation {
                stage: denied.stage,
                reason: denied.reason,
            };
        }

        // Step 2: Public (non-private-portfolio) findings publish directly once
        // room membership & principal are confirmed active.
        if !contains_private_portfolio {
            if let Err(denied) = self.check_pre_persistence(ctx) {
                return DisclosureGateOutcome::BlockedByRevocation {
                    stage: denied.stage,
                    reason: denied.reason,
                };
            }
            return DisclosureGateOutcome::RoomPublished { approval: None };
        }

        let Some(binding_id) = ctx.service_binding_id.clone() else {
            // Fail closed: private portfolio data without a binding id cannot publish to room.
            return DisclosureGateOutcome::BlockedByRevocation {
                stage: ReauthorizationStage::PreDelivery,
                reason: RuntimeRevocationReason::InvalidIdentifier {
                    field: "service_binding_id".to_string(),
                },
            };
        };

        let content_sha256 = compute_disclosure_content_sha256(proposed_summary);
        let make_requirement =
            |denial_reason: Option<DisclosureDenial>| PendingDisclosureRequirement {
                owner_principal_id: ctx.owner_principal_id.as_str().to_string(),
                requester_bot_id: ctx.acting_bot_id.as_str().to_string(),
                source_binding_id: binding_id.clone(),
                source_run_id: source_run_id.to_string(),
                destination_room_id: ctx.room_id.as_str().to_string(),
                target_audience_scope: target_audience,
                proposed_summary: proposed_summary.to_string(),
                content_sha256: content_sha256.clone(),
                policy_version: ctx.policy_version,
                denial_reason,
            };

        // Step 3: If audience is owner_only or no disclosure_id was provided,
        // keep private findings strictly owner-visible after confirming
        // pre-persistence revocation status.
        if !target_audience.includes_room_audience() {
            if let Err(denied) = self.check_pre_persistence(ctx) {
                return DisclosureGateOutcome::BlockedByRevocation {
                    stage: denied.stage,
                    reason: denied.reason,
                };
            }
            return DisclosureGateOutcome::OwnerVisibleOnly {
                requirement: make_requirement(None),
            };
        }
        let Some(disclosure_id) = disclosure_id.map(str::trim).filter(|s| !s.is_empty()) else {
            if let Err(denied) = self.check_pre_persistence(ctx) {
                return DisclosureGateOutcome::BlockedByRevocation {
                    stage: denied.stage,
                    reason: denied.reason,
                };
            }
            return DisclosureGateOutcome::OwnerVisibleOnly {
                requirement: make_requirement(None),
            };
        };

        // Step 4: Verify invocation-bound disclosure approval via injectable seam.
        let check_req = DisclosureCheckRequest {
            disclosure_id: disclosure_id.to_string(),
            owner_principal_id: ctx.owner_principal_id.clone(),
            requester_bot_id: ctx.acting_bot_id.clone(),
            source_binding_id: binding_id.clone(),
            source_run_id: source_run_id.to_string(),
            destination_room_id: ctx.room_id.clone(),
            audience_scope: target_audience,
            proposed_summary: proposed_summary.to_string(),
            content_sha256: content_sha256.clone(),
            policy_version: ctx.policy_version,
            now: ctx.now,
        };

        match self.verifier.verify_and_consume_approval(&check_req).await {
            Ok(approval) => {
                // Step 5: Final post-verification revocation check to close TOCTOU window.
                if let Err(denied) = self.check_pre_persistence(ctx) {
                    return DisclosureGateOutcome::BlockedByRevocation {
                        stage: denied.stage,
                        reason: denied.reason,
                    };
                }
                DisclosureGateOutcome::RoomPublished {
                    approval: Some(approval),
                }
            }
            Err(DisclosureDenial::ServiceBindingRevoked { binding_id }) => {
                DisclosureGateOutcome::BlockedByRevocation {
                    stage: ReauthorizationStage::PreDelivery,
                    reason: RuntimeRevocationReason::ServiceBindingRevoked {
                        binding_id,
                        epoch: self.runtime_bus.epoch(),
                    },
                }
            }
            Err(denial) => DisclosureGateOutcome::OwnerVisibleOnly {
                requirement: make_requirement(Some(denial)),
            },
        }
    }
}

fn map_live_cache_revocation(reason: LiveCacheRevocationReason) -> RuntimeRevocationReason {
    match reason {
        LiveCacheRevocationReason::ServiceBindingRevoked {
            service_binding_id,
            epoch,
        } => RuntimeRevocationReason::ServiceBindingRevoked {
            binding_id: service_binding_id,
            epoch,
        },
        LiveCacheRevocationReason::PrincipalRevoked {
            principal_id,
            epoch,
        } => RuntimeRevocationReason::PrincipalRevoked {
            principal_id,
            epoch,
        },
        LiveCacheRevocationReason::PolicyVersionSuperseded {
            principal_id,
            policy_version,
            min_active_policy_version,
            epoch,
        } => RuntimeRevocationReason::PolicyVersionSuperseded {
            principal_id,
            policy_version,
            min_active_policy_version,
            epoch,
        },
    }
}

/// Lifecycle status of a versioned live Night Wire briefing (PRD R011 / R012).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LiveBriefingStatus {
    Current,
    Superseded,
}

/// Immutable snapshot of one versioned live Night Wire briefing preserved across
/// mandate re-briefing updates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveBriefingVersion {
    pub briefing_id: String,
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    pub status: LiveBriefingStatus,
    pub mandate: MandateConfig,
    pub generated_at: DateTime<Utc>,
    pub visibility: PublicationVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_binding_id: Option<String>,
    pub reused_cached_evidence_ids: Vec<String>,
    pub lede: LedeDraft,
    pub dispatches: Vec<DispatchDraft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disclosure_approval: Option<VerifiedDisclosureApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_disclosure: Option<PendingDisclosureRequirement>,
}

/// Append-only history of versioned live Night Wire briefings for one room.
///
/// Re-briefing on a mandate change supersedes the prior `Current` version
/// without overwriting or deleting historical versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveBriefingHistory {
    room_id: String,
    versions: Vec<LiveBriefingVersion>,
}

impl LiveBriefingHistory {
    /// Creates an empty versioned briefing history for `room_id`.
    pub fn new(room_id: &RoomId) -> Self {
        Self {
            room_id: room_id.as_str().to_string(),
            versions: Vec::new(),
        }
    }

    pub fn room_id(&self) -> &str {
        &self.room_id
    }

    /// Returns the currently active (`status == Current`) briefing version.
    pub fn current(&self) -> Option<&LiveBriefingVersion> {
        self.versions
            .iter()
            .rev()
            .find(|v| v.status == LiveBriefingStatus::Current)
    }

    /// Looks up a preserved historical or current briefing by version number (`1`-based).
    pub fn version(&self, version: u64) -> Option<&LiveBriefingVersion> {
        self.versions.iter().find(|v| v.version == version)
    }

    /// Returns every preserved briefing version in chronological order (`v1`, `v2`, ...).
    pub fn all_versions(&self) -> &[LiveBriefingVersion] {
        &self.versions
    }

    /// Appends a newly completed live briefing as the next monotonic version,
    /// marking the previous `Current` version `Superseded` while preserving its
    /// contents verbatim.
    #[allow(clippy::too_many_arguments)]
    pub fn record_version(
        &mut self,
        briefing_id: String,
        mandate: MandateConfig,
        generated_at: DateTime<Utc>,
        visibility: PublicationVisibility,
        source_binding_id: Option<String>,
        reused_cached_evidence_ids: Vec<String>,
        lede: LedeDraft,
        dispatches: Vec<DispatchDraft>,
        disclosure_approval: Option<VerifiedDisclosureApproval>,
        pending_disclosure: Option<PendingDisclosureRequirement>,
    ) -> &LiveBriefingVersion {
        let mut prior_id = None;
        let mut next_version = 1_u64;
        if let Some(prev) = self
            .versions
            .iter_mut()
            .rev()
            .find(|v| v.status == LiveBriefingStatus::Current)
        {
            prev.status = LiveBriefingStatus::Superseded;
            prior_id = Some(prev.briefing_id.clone());
            next_version = prev.version.saturating_add(1);
        }

        self.versions.push(LiveBriefingVersion {
            briefing_id,
            version: next_version,
            supersedes: prior_id,
            status: LiveBriefingStatus::Current,
            mandate,
            generated_at,
            visibility,
            source_binding_id,
            reused_cached_evidence_ids,
            lede,
            dispatches,
            disclosure_approval,
            pending_disclosure,
        });
        self.versions.last().expect("version just pushed")
    }
}

/// Filters cached [`EvidenceEnvelope`] items eligible for reuse during live
/// mandate re-briefing: requires `Fresh` status, non-empty payload, and active
/// non-revoked access on [`DisclosureBarrier`].
pub fn collect_reusable_fresh_evidence_ids<T>(
    envelopes: &[EvidenceEnvelope<T>],
    barrier: &DisclosureBarrier,
    ctx: &LiveAccessContext,
) -> Result<Vec<String>, ReauthorizationDenied> {
    barrier.check_pre_execution(ctx)?;
    Ok(envelopes
        .iter()
        .filter(|env| {
            env.freshness_status == EvidenceFreshnessStatus::Fresh && env.payload.is_some()
        })
        .map(|env| env.evidence_id.clone())
        .collect())
}
