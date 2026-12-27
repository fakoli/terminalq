//! Separate read-vs-disclosure authorization barrier, `disclosure_proposals` v6
//! SQLite verifier seam, `RevocationBus` mid-run revocation enforcement, and
//! versioned live mandate re-briefing history (PRD R011 / R012 / D006).
//!
//! Guarantees:
//! - Private `ServiceBinding` portfolio findings (produced by `VIGIL` or
//!   synthesized into `ATLAS`) remain strictly owner-visible (`OwnerOnly`)
//!   until an invocation-bound `04-memory-services` disclosure approval matches
//!   the exact canonical published payload summary, SHA-256 content digest,
//!   audience scope, destination room, source binding, source run, owner
//!   principal, and active policy version.
//! - [`SqliteDisclosureVerifier`] queries `store_pool` strictly read-only and
//!   persists single-use approval consumption durably in a separate SQLite WAL
//!   consumption ledger (`consumption_pool` / `live_disclosure_consumptions`)
//!   so managed v6 store reopening (`open_local`) is never invalidated while
//!   replays fail closed across restarts and multiple verifier instances; it
//!   also enforces `service_bindings.status == 'connected'`,
//!   `privacy_policy_epochs`, `service_binding_bot_grants`,
//!   `service_binding_room_grants`, and `room_privacy_policies`.
//! - Revoking a `ServiceBinding`, disconnecting an account, removing ANY room
//!   member (owner or non-owner), revoking a principal, expiring a grant, or
//!   advancing `policy_version` on `terminalq-runtime`'s [`RuntimeRevocationBus`]
//!   (or the live adapter cache [`LiveCacheRevocationBus`]) blocks subsequent
//!   provider calls, cache reuse, and publication immediately without burning
//!   unconsumed single-use disclosure approvals.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::ServiceScope;
use terminalq_domain::room::RoomId;
use terminalq_finance::MandateConfig;
use terminalq_runtime::revocation_bus::{
    AccountRef, DisclosureAudienceScope, ReauthorizationDenied, ReauthorizationProof,
    ReauthorizationStage, RevocationBus as RuntimeRevocationBus,
    RevocationEvent as RuntimeRevocationEvent, RevocationReason as RuntimeRevocationReason,
    WorkAuthorization,
};
use thiserror::Error;
use tokio::sync::broadcast;

use crate::adapters::{EvidenceEnvelope, EvidenceFreshnessStatus};
use crate::cache::{
    AdapterCacheKey, RevocationBus as LiveCacheRevocationBus,
    RevocationReason as LiveCacheRevocationReason,
};
use crate::portfolio_ingest::hex_lower;
use crate::prompts::{DispatchDraft, LedeDraft};

/// Maximum `disclosure_proposals.proposed_summary` character length in v6 SQLite (`length()`).
pub const MAX_DISCLOSURE_PROPOSED_SUMMARY_LEN: usize = 4000;

/// Maximum future clock skew permitted when re-checking cached envelope freshness (5 min).
const MAX_ENVELOPE_FUTURE_SKEW_SECS: i64 = 300;

/// Object-safe boxed future returned by [`DisclosureVerifier`].
pub type DisclosureFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Computes the canonical 64-character lowercase SHA-256 digest of a proposed
/// disclosure summary (`disclosure_proposals.content_sha256`).
pub fn compute_disclosure_content_sha256(proposed_summary: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(proposed_summary.as_bytes());
    hex_lower(&hasher.finalize())
}

/// Serializes the full room-published private payload (`ATLAS` `LedeDraft` plus
/// every `contains_private_portfolio == true` specialist `DispatchDraft`) into a
/// deterministic canonical JSON string bound to `disclosure_proposals.proposed_summary`
/// and `content_sha256` (PRD R012 / D006).
///
/// Binding every published private field prevents any unbound `headline`,
/// `verdict`, `observations`, `interpretations`, `dissent_summary`, or `VIGIL`
/// portfolio dispatch from bypassing owner disclosure approval.
pub fn canonical_disclosure_payload_summary(
    lede: &LedeDraft,
    dispatches: &[DispatchDraft],
) -> String {
    let private_dispatches: Vec<Value> = dispatches
        .iter()
        .filter(|d| d.contains_private_portfolio)
        .map(|d| {
            json!({
                "agent": d.agent.callsign(),
                "title": d.title,
                "summary": d.summary,
                "stance": d.stance,
                "dissent": d.dissent,
                "observations": d.observations,
                "interpretations": d.interpretations,
                "citations": d.citations,
            })
        })
        .collect();

    let canonical = json!({
        "headline": lede.headline,
        "summary": lede.summary,
        "verdict": lede.verdict,
        "verdict_code": lede.verdict_code,
        "confidence_label": lede.confidence_label,
        "dissent_summary": lede.dissent_summary,
        "observations": lede.observations,
        "interpretations": lede.interpretations,
        "citations": lede.citations,
        "private_dispatches": private_dispatches,
    });
    serde_json::to_string(&canonical).unwrap_or_else(|_| lede.summary.clone())
}

/// Builds the canonical room-published private payload summary and validates
/// that its character length fits within v6 SQLite's
/// `disclosure_proposals.proposed_summary` limit (`<= 4000` characters).
pub fn checked_disclosure_payload_summary(
    lede: &LedeDraft,
    dispatches: &[DispatchDraft],
) -> Result<String, DisclosureDenial> {
    let summary = canonical_disclosure_payload_summary(lede, dispatches);
    let actual_chars = summary.chars().count();
    if actual_chars > MAX_DISCLOSURE_PROPOSED_SUMMARY_LEN {
        return Err(DisclosureDenial::PayloadExceedsSummaryLimit {
            actual_chars,
            max_chars: MAX_DISCLOSURE_PROPOSED_SUMMARY_LEN,
        });
    }
    Ok(summary)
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
/// matches exact canonical payload summary, digest, audience, room, binding,
/// and invocation.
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

    #[error("source service binding {binding_id:?} is revoked, expired, or unavailable")]
    ServiceBindingRevoked { binding_id: String },

    #[error("service binding {binding_id:?} lacks an active bot or room grant")]
    BindingGrantDenied { binding_id: String, detail: String },

    #[error("room privacy policy denies service disclosure for room {room_id:?}")]
    RoomPrivacyPolicyDenied { room_id: String },

    #[error(
        "canonical private disclosure payload ({actual_chars} chars) exceeds disclosure_proposals limit ({max_chars} chars)"
    )]
    PayloadExceedsSummaryLimit {
        actual_chars: usize,
        max_chars: usize,
    },

    #[error("disclosure storage verification failed: {detail}")]
    StorageError { detail: String },
}

/// Injectable verification seam for `terminalq-store`'s `disclosure_proposals`
/// v6 table (PRD R012 / D006).
///
/// Separates read-only verification (`verify_approval`) from atomic single-use
/// consumption (`verify_and_consume_approval`) so [`DisclosureBarrier`] can
/// complete its final `PrePersistence` revocation gate before committing
/// single-use consumption.
pub trait DisclosureVerifier: Send + Sync {
    /// Verifies that an explicit owner-approved, single-use, invocation-bound
    /// disclosure proposal matches the exact payload summary, content SHA-256,
    /// audience, room, binding, run, grants, and policy version WITHOUT
    /// consuming it yet.
    fn verify_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>>;

    /// Atomically re-verifies and durably consumes the single-use disclosure
    /// approval so no subsequent invocation or restart can replay it.
    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>>;
}

/// Shared proposal fields validated identically by [`SqliteDisclosureVerifier`]
/// and [`InMemoryDisclosureVerifier`].
struct ProposalFields<'a> {
    disclosure_id: &'a str,
    owner_principal_id: &'a str,
    requester_bot_id: &'a str,
    source_binding_id: Option<&'a str>,
    source_run_id: &'a str,
    destination_room_id: &'a str,
    audience_scope: &'a str,
    proposed_summary: &'a str,
    content_sha256: &'a str,
    policy_version: u64,
    decision_policy_version: Option<u64>,
    approved: bool,
    status: &'a str,
    already_consumed: bool,
    non_recallable_acknowledged: bool,
    decider_principal_id: Option<&'a str>,
    expires_at: DateTime<Utc>,
}

fn validate_proposal_fields(
    proposal: &ProposalFields<'_>,
    request: &DisclosureCheckRequest,
) -> Result<VerifiedDisclosureApproval, DisclosureDenial> {
    if request.policy_version == 0 || request.policy_version > i64::MAX as u64 {
        return Err(DisclosureDenial::PolicyVersionMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    let expected_digest = compute_disclosure_content_sha256(&request.proposed_summary);
    if expected_digest != request.content_sha256 {
        return Err(DisclosureDenial::SummaryOrDigestMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if !proposal.approved {
        return Err(DisclosureDenial::NotApproved {
            disclosure_id: request.disclosure_id.clone(),
            status: proposal.status.to_string(),
        });
    }
    if proposal.already_consumed {
        return Err(DisclosureDenial::AlreadyConsumed {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if !proposal.non_recallable_acknowledged {
        return Err(DisclosureDenial::NonRecallableNotAcknowledged {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if proposal.owner_principal_id != request.owner_principal_id.as_str() {
        return Err(DisclosureDenial::OwnerMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    let Some(decider) = proposal.decider_principal_id else {
        return Err(DisclosureDenial::DeciderNotOwner {
            disclosure_id: request.disclosure_id.clone(),
        });
    };
    if decider != proposal.owner_principal_id {
        return Err(DisclosureDenial::DeciderNotOwner {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if proposal.requester_bot_id != request.requester_bot_id.as_str() {
        return Err(DisclosureDenial::RequesterBotMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if proposal.source_binding_id != Some(request.source_binding_id.as_str()) {
        return Err(DisclosureDenial::SourceBindingMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if proposal.source_run_id != request.source_run_id {
        return Err(DisclosureDenial::InvocationMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if proposal.destination_room_id != request.destination_room_id.as_str() {
        return Err(DisclosureDenial::DestinationRoomMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if proposal.audience_scope != request.audience_scope.as_str() {
        return Err(DisclosureDenial::AudienceMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if proposal.proposed_summary != request.proposed_summary
        || proposal.content_sha256 != request.content_sha256
    {
        return Err(DisclosureDenial::SummaryOrDigestMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if proposal.policy_version != request.policy_version
        || proposal.decision_policy_version != Some(request.policy_version)
    {
        return Err(DisclosureDenial::PolicyVersionMismatch {
            disclosure_id: request.disclosure_id.clone(),
        });
    }
    if request.now >= proposal.expires_at {
        return Err(DisclosureDenial::Expired {
            disclosure_id: request.disclosure_id.clone(),
        });
    }

    Ok(VerifiedDisclosureApproval {
        disclosure_id: proposal.disclosure_id.to_string(),
        decider_principal_id: decider.to_string(),
        approved_policy_version: request.policy_version,
        audience_scope: request.audience_scope,
        content_sha256: proposal.content_sha256.to_string(),
        source_run_id: proposal.source_run_id.to_string(),
        verified_at: request.now,
    })
}

/// Fail-closed default [`DisclosureVerifier`] that denies all room disclosures,
/// keeping private portfolio findings strictly owner-visible until a real store
/// or custom verifier is configured.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyAllDisclosureVerifier;

impl DisclosureVerifier for DenyAllDisclosureVerifier {
    fn verify_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        let disclosure_id = request.disclosure_id.clone();
        Box::pin(async move { Err(DisclosureDenial::NotFound { disclosure_id }) })
    }

    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        let disclosure_id = request.disclosure_id.clone();
        Box::pin(async move { Err(DisclosureDenial::NotFound { disclosure_id }) })
    }
}

/// Production [`DisclosureVerifier`] wired read-only against `terminalq-store`'s
/// v6 `disclosure_proposals`, `service_bindings`, `privacy_policy_epochs`,
/// `service_binding_bot_grants`, `service_binding_room_grants`, and
/// `room_privacy_policies` SQLite tables, paired with a separate durable
/// consumption ledger SQLite database (`consumption_pool`).
///
/// Keeping `store_pool` strictly read-only preserves 100% compatibility with
/// `terminalq-store`'s exact v6 schema validation on store reopen (`open_local`),
/// while persisting single-use consumption durably in `consumption_pool` so
/// replays fail closed across process restarts and multiple verifier instances.
#[derive(Debug, Clone)]
pub struct SqliteDisclosureVerifier {
    store_pool: SqlitePool,
    consumption_pool: SqlitePool,
}

impl SqliteDisclosureVerifier {
    /// Creates a verifier backed by a migrated v6 `terminalq-store` SQLite pool
    /// (queried read-only) and a separate durable SQLite consumption ledger pool.
    pub fn new(store_pool: SqlitePool, consumption_pool: SqlitePool) -> Self {
        Self {
            store_pool,
            consumption_pool,
        }
    }

    /// Opens (or creates) a dedicated SQLite WAL consumption ledger database at
    /// `consumption_db_path` paired with a read-only `store_pool` handle to the
    /// managed v6 `terminalq-store` database.
    pub async fn open_with_consumption_db(
        store_pool: SqlitePool,
        consumption_db_path: &Path,
    ) -> Result<Self, DisclosureDenial> {
        let opts = SqliteConnectOptions::new()
            .filename(consumption_db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        let consumption_pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .map_err(|err| DisclosureDenial::StorageError {
                detail: err.to_string(),
            })?;
        let verifier = Self {
            store_pool,
            consumption_pool,
        };
        verifier.ensure_consumption_table().await?;
        Ok(verifier)
    }

    async fn ensure_consumption_table(&self) -> Result<(), DisclosureDenial> {
        // Guard against accidentally pointing `consumption_pool` at the managed
        // `terminalq-store` v6 database (which validates exact table lists on reopen).
        let is_managed_store: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'disclosure_proposals'",
        )
        .fetch_optional(&self.consumption_pool)
        .await
        .map_err(|err| DisclosureDenial::StorageError {
            detail: err.to_string(),
        })?;
        if is_managed_store.is_some() {
            return Err(DisclosureDenial::StorageError {
                detail: "consumption_pool must be a separate SQLite database from terminalq-store"
                    .to_string(),
            });
        }

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS live_disclosure_consumptions (
                disclosure_id TEXT NOT NULL PRIMARY KEY,
                source_run_id TEXT NOT NULL,
                content_sha256 TEXT NOT NULL,
                consumed_at TEXT NOT NULL
            )",
        )
        .execute(&self.consumption_pool)
        .await
        .map_err(|err| DisclosureDenial::StorageError {
            detail: err.to_string(),
        })?;
        Ok(())
    }

    async fn evaluate_in_tx(
        &self,
        request: &DisclosureCheckRequest,
        consume: bool,
    ) -> Result<VerifiedDisclosureApproval, DisclosureDenial> {
        let expected_pv = i64::try_from(request.policy_version)
            .ok()
            .filter(|&v| v >= 1)
            .ok_or_else(|| DisclosureDenial::PolicyVersionMismatch {
                disclosure_id: request.disclosure_id.clone(),
            })?;
        if request.proposed_summary.chars().count() > MAX_DISCLOSURE_PROPOSED_SUMMARY_LEN {
            return Err(DisclosureDenial::PayloadExceedsSummaryLimit {
                actual_chars: request.proposed_summary.chars().count(),
                max_chars: MAX_DISCLOSURE_PROPOSED_SUMMARY_LEN,
            });
        }

        self.ensure_consumption_table().await?;

        // 1. Check durable single-use consumption ledger (never mutating store_pool!).
        let already_consumed_row: Option<String> = sqlx::query_scalar(
            "SELECT disclosure_id FROM live_disclosure_consumptions WHERE disclosure_id = ?",
        )
        .bind(&request.disclosure_id)
        .fetch_optional(&self.consumption_pool)
        .await
        .map_err(|err| DisclosureDenial::StorageError {
            detail: err.to_string(),
        })?;

        // 2. Read-only snapshot transaction on managed v6 terminalq-store.
        let mut tx =
            self.store_pool
                .begin()
                .await
                .map_err(|err| DisclosureDenial::StorageError {
                    detail: err.to_string(),
                })?;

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
        .fetch_optional(&mut *tx)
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
        let policy_version_i64: i64 = row.get("policy_version");
        let status: String = row.get("status");
        let expires_at_raw: String = row.get("expires_at");
        let decider_principal_id: Option<String> = row.get("decider_principal_id");
        let decision: Option<String> = row.get("decision");
        let decision_policy_version_i64: Option<i64> = row.get("decision_policy_version");
        let non_recallable_acknowledged: i64 = row.get("non_recallable_acknowledged");
        let published_contribution_id: Option<String> = row.get("published_contribution_id");

        let expires_at = DateTime::parse_from_rfc3339(&expires_at_raw)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|_| DisclosureDenial::StorageError {
                detail: "disclosure_proposals.expires_at is not valid RFC3339".to_string(),
            })?;
        let policy_version = u64::try_from(policy_version_i64).unwrap_or(0);
        let decision_policy_version =
            decision_policy_version_i64.and_then(|v| u64::try_from(v).ok());

        let approval = validate_proposal_fields(
            &ProposalFields {
                disclosure_id: &request.disclosure_id,
                owner_principal_id: &owner_principal_id,
                requester_bot_id: &requester_bot_id,
                source_binding_id: source_binding_id.as_deref(),
                source_run_id: &source_run_id,
                destination_room_id: &destination_room_id,
                audience_scope: &audience_scope,
                proposed_summary: &proposed_summary,
                content_sha256: &content_sha256,
                policy_version,
                decision_policy_version,
                approved: status == "approved" && decision.as_deref() == Some("approve_once"),
                status: &status,
                already_consumed: already_consumed_row.is_some()
                    || published_contribution_id.is_some(),
                non_recallable_acknowledged: non_recallable_acknowledged == 1,
                decider_principal_id: decider_principal_id.as_deref(),
                expires_at,
            },
            request,
        )?;

        // 3. Verify owner privacy_policy_epochs has not superseded request.policy_version.
        let epoch_pv: Option<i64> = sqlx::query_scalar(
            "SELECT policy_version FROM privacy_policy_epochs WHERE owner_principal_id = ?",
        )
        .bind(request.owner_principal_id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|err| DisclosureDenial::StorageError {
            detail: err.to_string(),
        })?;
        if let Some(min_pv) = epoch_pv {
            if expected_pv < min_pv {
                return Err(DisclosureDenial::PolicyVersionMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
        }

        // 4. Verify service_bindings is still connected, available, unexpired, and matches policy_version.
        let binding_row = sqlx::query(
            "SELECT status, vault_status, owner_principal_id, provider, policy_version, expires_at
             FROM service_bindings
             WHERE binding_id = ?",
        )
        .bind(&request.source_binding_id)
        .fetch_optional(&mut *tx)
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
        let b_provider: String = b_row.get("provider");
        let b_policy_version: i64 = b_row.get("policy_version");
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
        if b_policy_version > expected_pv {
            return Err(DisclosureDenial::PolicyVersionMismatch {
                disclosure_id: request.disclosure_id.clone(),
            });
        }

        // 5. Verify active bot grant and room grant in v6 SQLite tables.
        let bot_grant_pv: Option<i64> = sqlx::query_scalar(
            "SELECT policy_version FROM service_binding_bot_grants
             WHERE binding_id = ? AND bot_id = ? AND granted_by_principal_id = ?",
        )
        .bind(&request.source_binding_id)
        .bind(request.requester_bot_id.as_str())
        .bind(request.owner_principal_id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|err| DisclosureDenial::StorageError {
            detail: err.to_string(),
        })?;
        match bot_grant_pv {
            None => {
                return Err(DisclosureDenial::BindingGrantDenied {
                    binding_id: request.source_binding_id.clone(),
                    detail: format!(
                        "missing service_binding_bot_grants row for bot {}",
                        request.requester_bot_id
                    ),
                });
            }
            Some(grant_pv) if grant_pv > expected_pv => {
                return Err(DisclosureDenial::PolicyVersionMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            Some(_) => {}
        }

        let room_grant_pv: Option<i64> = sqlx::query_scalar(
            "SELECT policy_version FROM service_binding_room_grants
             WHERE binding_id = ? AND room_id = ? AND granted_by_principal_id = ?",
        )
        .bind(&request.source_binding_id)
        .bind(request.destination_room_id.as_str())
        .bind(request.owner_principal_id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|err| DisclosureDenial::StorageError {
            detail: err.to_string(),
        })?;
        match room_grant_pv {
            None => {
                return Err(DisclosureDenial::BindingGrantDenied {
                    binding_id: request.source_binding_id.clone(),
                    detail: format!(
                        "missing service_binding_room_grants row for room {}",
                        request.destination_room_id
                    ),
                });
            }
            Some(grant_pv) if grant_pv > expected_pv => {
                return Err(DisclosureDenial::PolicyVersionMismatch {
                    disclosure_id: request.disclosure_id.clone(),
                });
            }
            Some(_) => {}
        }

        // 6. Verify room_privacy_policies allows service invocations for this provider.
        let rpp_row = sqlx::query(
            "SELECT allow_service_invocations, allowed_service_providers_json
             FROM room_privacy_policies
             WHERE room_id = ?",
        )
        .bind(request.destination_room_id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|err| DisclosureDenial::StorageError {
            detail: err.to_string(),
        })?;
        let Some(rpp) = rpp_row else {
            return Err(DisclosureDenial::RoomPrivacyPolicyDenied {
                room_id: request.destination_room_id.as_str().to_string(),
            });
        };
        let allow_invocations: i64 = rpp.get("allow_service_invocations");
        let providers_json: String = rpp.get("allowed_service_providers_json");
        let allowed_providers: Vec<String> =
            serde_json::from_str(&providers_json).unwrap_or_default();
        if allow_invocations != 1 || !allowed_providers.iter().any(|p| p == &b_provider) {
            return Err(DisclosureDenial::RoomPrivacyPolicyDenied {
                room_id: request.destination_room_id.as_str().to_string(),
            });
        }
        drop(tx);

        // 7. Durably record single-use consumption inside the separate consumption ledger DB.
        if consume {
            let consumed_at = request.now.to_rfc3339_opts(SecondsFormat::Secs, true);
            let mut c_tx = self.consumption_pool.begin().await.map_err(|err| {
                DisclosureDenial::StorageError {
                    detail: err.to_string(),
                }
            })?;
            let insert_res = sqlx::query(
                "INSERT INTO live_disclosure_consumptions (
                    disclosure_id, source_run_id, content_sha256, consumed_at
                 ) VALUES (?, ?, ?, ?)",
            )
            .bind(&request.disclosure_id)
            .bind(&request.source_run_id)
            .bind(&request.content_sha256)
            .bind(&consumed_at)
            .execute(&mut *c_tx)
            .await;

            match insert_res {
                Ok(_) => {
                    c_tx.commit()
                        .await
                        .map_err(|err| DisclosureDenial::StorageError {
                            detail: err.to_string(),
                        })?;
                }
                Err(sqlx::Error::Database(db_err)) if db_err.is_unique_violation() => {
                    return Err(DisclosureDenial::AlreadyConsumed {
                        disclosure_id: request.disclosure_id.clone(),
                    });
                }
                Err(err) => {
                    return Err(DisclosureDenial::StorageError {
                        detail: err.to_string(),
                    });
                }
            }
        }

        Ok(approval)
    }
}

impl DisclosureVerifier for SqliteDisclosureVerifier {
    fn verify_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        Box::pin(async move { self.evaluate_in_tx(request, false).await })
    }

    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        Box::pin(async move { self.evaluate_in_tx(request, true).await })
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

    fn evaluate(
        &self,
        request: &DisclosureCheckRequest,
        consume: bool,
    ) -> Result<VerifiedDisclosureApproval, DisclosureDenial> {
        let mut guard = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(rec) = guard.get_mut(&request.disclosure_id) else {
            return Err(DisclosureDenial::NotFound {
                disclosure_id: request.disclosure_id.clone(),
            });
        };
        let approval = validate_proposal_fields(
            &ProposalFields {
                disclosure_id: &rec.disclosure_id,
                owner_principal_id: rec.owner_principal_id.as_str(),
                requester_bot_id: rec.requester_bot_id.as_str(),
                source_binding_id: Some(rec.source_binding_id.as_str()),
                source_run_id: &rec.source_run_id,
                destination_room_id: rec.destination_room_id.as_str(),
                audience_scope: rec.audience_scope.as_str(),
                proposed_summary: &rec.proposed_summary,
                content_sha256: &rec.content_sha256,
                policy_version: rec.policy_version,
                decision_policy_version: Some(rec.policy_version),
                approved: rec.approved,
                status: if rec.approved { "approved" } else { "pending" },
                already_consumed: rec.consumed,
                non_recallable_acknowledged: rec.non_recallable_acknowledged,
                decider_principal_id: rec.decider_principal_id.as_ref().map(PrincipalId::as_str),
                expires_at: rec.expires_at,
            },
            request,
        )?;
        if consume {
            rec.consumed = true;
        }
        Ok(approval)
    }
}

impl DisclosureVerifier for InMemoryDisclosureVerifier {
    fn verify_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        Box::pin(async move { self.evaluate(request, false) })
    }

    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        Box::pin(async move { self.evaluate(request, true) })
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

/// Tracks room membership removal events observed on [`RuntimeRevocationBus`]
/// with a synchronized `observed_since_epoch` floor so:
/// - A newly constructed barrier detects any earlier room-membership change
///   between `enqueued_epoch` and barrier creation (`enqueued_epoch < observed_since_epoch`).
/// - Broadcast channel lag advances `observed_since_epoch` to the current
///   `RuntimeRevocationBus::epoch()`, failing closed only for requests whose
///   pre-lag audience cannot be established while automatically recovering for
///   all newly enqueued requests.
struct RoomMembershipTracker {
    rx: broadcast::Receiver<RuntimeRevocationEvent>,
    latest_removal_by_room: HashMap<String, (String, u64)>,
    observed_since_epoch: u64,
}

impl RoomMembershipTracker {
    fn drain(&mut self, runtime_bus: &RuntimeRevocationBus) {
        loop {
            match self.rx.try_recv() {
                Ok(RuntimeRevocationEvent::RoomMemberRemoved {
                    room_id,
                    principal_id,
                    epoch,
                    ..
                }) => {
                    self.latest_removal_by_room
                        .entry(room_id)
                        .and_modify(|slot| {
                            if epoch >= slot.1 {
                                *slot = (principal_id.clone(), epoch);
                            }
                        })
                        .or_insert((principal_id, epoch));
                }
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    // Sample the authoritative bus epoch *after* observing lag.
                    // `RuntimeRevocationBus` advances `state.epoch` before `tx.send`,
                    // guaranteeing `post_lag_epoch >=` every evicted event's epoch.
                    let post_lag_epoch = runtime_bus.epoch();
                    self.observed_since_epoch = self.observed_since_epoch.max(post_lag_epoch);
                }
                Err(broadcast::error::TryRecvError::Closed) => break,
            }
        }
    }
}

/// Combined revocation and read-vs-disclosure consent barrier enforced across
/// live Night Wire orchestration (PRD R012 / D006).
pub struct DisclosureBarrier {
    runtime_bus: Arc<RuntimeRevocationBus>,
    live_cache_bus: Option<Arc<LiveCacheRevocationBus>>,
    verifier: Arc<dyn DisclosureVerifier>,
    room_tracker: Mutex<RoomMembershipTracker>,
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
        let rx = runtime_bus.subscribe();
        let observed_since_epoch = runtime_bus.epoch();
        Self {
            runtime_bus,
            live_cache_bus: None,
            verifier,
            room_tracker: Mutex::new(RoomMembershipTracker {
                rx,
                latest_removal_by_room: HashMap::new(),
                observed_since_epoch,
            }),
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
        self.check_stage(ctx, ReauthorizationStage::PreExecution, None)
    }

    /// Runs the [`ReauthorizationStage::PreDelivery`] revocation check before
    /// emitting specialist or Chief results.
    pub fn check_pre_delivery(
        &self,
        ctx: &LiveAccessContext,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        self.check_stage(ctx, ReauthorizationStage::PreDelivery, None)
    }

    /// Runs the [`ReauthorizationStage::PrePersistence`] revocation check before
    /// recording briefing history or cache reuse.
    pub fn check_pre_persistence(
        &self,
        ctx: &LiveAccessContext,
    ) -> Result<ReauthorizationProof, ReauthorizationDenied> {
        self.check_stage(ctx, ReauthorizationStage::PrePersistence, None)
    }

    fn check_room_audience_membership_unchanged(
        &self,
        ctx: &LiveAccessContext,
        stage: ReauthorizationStage,
    ) -> Result<(), ReauthorizationDenied> {
        let mut tracker = self
            .room_tracker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tracker.drain(&self.runtime_bus);
        let current_epoch = self.runtime_bus.epoch();
        if let Some((removed_principal, removal_epoch)) =
            tracker.latest_removal_by_room.get(ctx.room_id.as_str())
        {
            if *removal_epoch > ctx.enqueued_epoch {
                return Err(ReauthorizationDenied {
                    operation_id: ctx.operation_id.clone(),
                    stage,
                    reason: RuntimeRevocationReason::RoomMemberRemoved {
                        room_id: ctx.room_id.as_str().to_string(),
                        principal_id: removed_principal.clone(),
                        epoch: *removal_epoch,
                    },
                    current_epoch,
                    checked_at: ctx.now,
                });
            }
        }
        if ctx.enqueued_epoch < tracker.observed_since_epoch {
            return Err(ReauthorizationDenied {
                operation_id: ctx.operation_id.clone(),
                stage,
                reason: RuntimeRevocationReason::StaleAuthorizationEpoch {
                    observed_epoch: ctx.enqueued_epoch,
                    revoked_at_epoch: tracker.observed_since_epoch,
                },
                current_epoch,
                checked_at: ctx.now,
            });
        }
        Ok(())
    }

    async fn check_durable_live_cache_bus(
        &self,
        ctx: &LiveAccessContext,
        stage: ReauthorizationStage,
    ) -> Result<(), ReauthorizationDenied> {
        let Some(cache_bus) = &self.live_cache_bus else {
            return Ok(());
        };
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
        if let Err(live_reason) = cache_bus.verify_key_durable(&probe_key, ctx.now).await {
            return Err(ReauthorizationDenied {
                operation_id: ctx.operation_id.clone(),
                stage,
                reason: map_live_cache_revocation(live_reason),
                current_epoch: self.runtime_bus.epoch(),
                checked_at: ctx.now,
            });
        }
        Ok(())
    }

    fn check_stage(
        &self,
        ctx: &LiveAccessContext,
        stage: ReauthorizationStage,
        disclosure_binding: Option<(&str, &str, DisclosureAudienceScope)>,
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

        // 2. If a disclosure is registered on RuntimeRevocationBus, forward its
        // exact disclosure_id, content_sha256, and audience_scope so
        // RuntimeRevocationBus also evaluates room_membership_epochs directly.
        let (bus_disclosure_id, bus_content_sha256, bus_audience) = match disclosure_binding {
            Some((disc_id, sha, aud)) if self.runtime_bus.get_disclosure(disc_id).is_some() => {
                (Some(disc_id.to_string()), Some(sha.to_string()), Some(aud))
            }
            _ => (None, None, None),
        };

        let work_auth = WorkAuthorization {
            operation_id: ctx.operation_id.clone(),
            owner_principal_id: ctx.owner_principal_id.clone(),
            acting_bot_id: Some(ctx.acting_bot_id.clone()),
            room_id: Some(ctx.room_id.clone()),
            binding_id: ctx.service_binding_id.clone(),
            account_ref: ctx.account_ref.clone(),
            grant_id: ctx.grant_id.clone(),
            required_scopes: ctx.required_scopes.clone(),
            disclosure_id: bus_disclosure_id,
            expected_content_sha256: bus_content_sha256,
            expected_audience_scope: bus_audience,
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
    /// Ordering guarantees (closing both TOCTOU and single-use burn races):
    /// 1. `PreDelivery` revocation check (and room membership check when
    ///    targeting a room audience).
    /// 2. Read-only [`DisclosureVerifier::verify_approval`] (does NOT burn
    ///    single-use approval yet).
    /// 3. `PrePersistence` revocation check (including `disclosure_id` on
    ///    `RuntimeRevocationBus` when registered + non-owner room removals).
    /// 4. Atomic [`DisclosureVerifier::verify_and_consume_approval`] only AFTER
    ///    all pre-consumption revocation checks succeed.
    /// 5. Final synchronous post-consumption `PrePersistence` revocation and
    ///    room-audience membership check immediately after awaiting consumption,
    ///    so revocations arriving during async consumption still block publication.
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
        let trimmed_disclosure_id = disclosure_id.map(str::trim).filter(|s| !s.is_empty());
        let content_sha256 = compute_disclosure_content_sha256(proposed_summary);
        let disclosure_binding =
            trimmed_disclosure_id.map(|id| (id, content_sha256.as_str(), target_audience));

        // Step 1: Immediate PreDelivery revocation & room membership check
        // (including fail-closed durable SQLite revocation lookup when attached).
        if let Err(denied) = self
            .check_durable_live_cache_bus(ctx, ReauthorizationStage::PreDelivery)
            .await
        {
            return DisclosureGateOutcome::BlockedByRevocation {
                stage: denied.stage,
                reason: denied.reason,
            };
        }
        if let Err(denied) =
            self.check_stage(ctx, ReauthorizationStage::PreDelivery, disclosure_binding)
        {
            return DisclosureGateOutcome::BlockedByRevocation {
                stage: denied.stage,
                reason: denied.reason,
            };
        }
        if target_audience.includes_room_audience() {
            if let Err(denied) = self
                .check_room_audience_membership_unchanged(ctx, ReauthorizationStage::PreDelivery)
            {
                return DisclosureGateOutcome::BlockedByRevocation {
                    stage: denied.stage,
                    reason: denied.reason,
                };
            }
        }

        // Step 2: Public (non-private-portfolio) findings publish directly once
        // non-revoked status is confirmed.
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
            return DisclosureGateOutcome::BlockedByRevocation {
                stage: ReauthorizationStage::PreDelivery,
                reason: RuntimeRevocationReason::InvalidIdentifier {
                    field: "service_binding_id".to_string(),
                },
            };
        };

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

        // Step 3: Without room audience or disclosure_id, keep private findings
        // strictly owner-visible after confirming PrePersistence revocation state.
        let Some(disclosure_id) =
            trimmed_disclosure_id.filter(|_| target_audience.includes_room_audience())
        else {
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

        // Step 4: Read-only disclosure verification (never burns approval before revocation gate).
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

        if let Err(err) = self.verifier.verify_approval(&check_req).await {
            return map_verifier_denial(err, &self.runtime_bus, make_requirement);
        }

        // Step 5: Final PrePersistence revocation & room-audience check BEFORE
        // durably consuming the single-use approval.
        if let Err(denied) = self
            .check_durable_live_cache_bus(ctx, ReauthorizationStage::PrePersistence)
            .await
        {
            return DisclosureGateOutcome::BlockedByRevocation {
                stage: denied.stage,
                reason: denied.reason,
            };
        }
        if let Err(denied) = self.check_stage(
            ctx,
            ReauthorizationStage::PrePersistence,
            disclosure_binding,
        ) {
            return DisclosureGateOutcome::BlockedByRevocation {
                stage: denied.stage,
                reason: denied.reason,
            };
        }
        if let Err(denied) =
            self.check_room_audience_membership_unchanged(ctx, ReauthorizationStage::PrePersistence)
        {
            return DisclosureGateOutcome::BlockedByRevocation {
                stage: denied.stage,
                reason: denied.reason,
            };
        }

        // Step 6: Atomically re-verify and durably consume the single-use approval,
        // then run a final post-consumption durable SQLite + in-memory revocation
        // and room-audience gate so any revocation occurring during the async
        // consumption await still blocks publication fail-closed.
        match self.verifier.verify_and_consume_approval(&check_req).await {
            Ok(approval) => {
                if let Err(denied) = self
                    .check_durable_live_cache_bus(ctx, ReauthorizationStage::PrePersistence)
                    .await
                {
                    return DisclosureGateOutcome::BlockedByRevocation {
                        stage: denied.stage,
                        reason: denied.reason,
                    };
                }
                if let Err(denied) = self.check_stage(
                    ctx,
                    ReauthorizationStage::PrePersistence,
                    disclosure_binding,
                ) {
                    return DisclosureGateOutcome::BlockedByRevocation {
                        stage: denied.stage,
                        reason: denied.reason,
                    };
                }
                if let Err(denied) = self.check_room_audience_membership_unchanged(
                    ctx,
                    ReauthorizationStage::PrePersistence,
                ) {
                    return DisclosureGateOutcome::BlockedByRevocation {
                        stage: denied.stage,
                        reason: denied.reason,
                    };
                }
                DisclosureGateOutcome::RoomPublished {
                    approval: Some(approval),
                }
            }
            Err(err) => map_verifier_denial(err, &self.runtime_bus, make_requirement),
        }
    }
}

fn map_verifier_denial(
    err: DisclosureDenial,
    runtime_bus: &RuntimeRevocationBus,
    make_requirement: impl FnOnce(Option<DisclosureDenial>) -> PendingDisclosureRequirement,
) -> DisclosureGateOutcome {
    match err {
        DisclosureDenial::ServiceBindingRevoked { binding_id } => {
            DisclosureGateOutcome::BlockedByRevocation {
                stage: ReauthorizationStage::PreDelivery,
                reason: RuntimeRevocationReason::ServiceBindingRevoked {
                    binding_id,
                    epoch: runtime_bus.epoch(),
                },
            }
        }
        denial => DisclosureGateOutcome::OwnerVisibleOnly {
            requirement: make_requirement(Some(denial)),
        },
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
        LiveCacheRevocationReason::RevocationStoreUnavailable { .. } => {
            RuntimeRevocationReason::StaleAuthorizationEpoch {
                observed_epoch: 0,
                revoked_at_epoch: u64::MAX,
            }
        }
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

/// Auth-partitioned provenance record for one fresh live observation observed
/// in a prior completed briefing version.
///
/// Keyed by `evidence_id`, the full 5-tuple [`AdapterCacheKey`]
/// `(principal_id, service_binding_id, policy_version, provider_id, canonical_query)`,
/// and `retrieved_at` so cross-partition re-briefings (different principal,
/// binding, policy version, provider, or query in the same room) never falsely
/// claim `CacheHit` reuse from another authorization partition.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ObservedFetchRecord {
    pub evidence_id: String,
    pub cache_key: AdapterCacheKey,
    pub retrieved_at: DateTime<Utc>,
}

/// Append-only history of versioned live Night Wire briefings for one room.
///
/// Re-briefing on a mandate change supersedes the prior `Current` version
/// without overwriting or deleting historical versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveBriefingHistory {
    room_id: String,
    versions: Vec<LiveBriefingVersion>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    observed_fetches: BTreeSet<ObservedFetchRecord>,
}

impl LiveBriefingHistory {
    /// Creates an empty versioned briefing history for `room_id`.
    pub fn new(room_id: &RoomId) -> Self {
        Self {
            room_id: room_id.as_str().to_string(),
            versions: Vec::new(),
            observed_fetches: BTreeSet::new(),
        }
    }

    /// Returns the deterministic sorted set of auth-partitioned
    /// [`ObservedFetchRecord`] entries observed in prior completed versions of
    /// this briefing history, used to prove positive same-partition prior-fetch
    /// provenance before promoting a reused envelope to `CacheHit`.
    pub fn observed_fetches(&self) -> &BTreeSet<ObservedFetchRecord> {
        &self.observed_fetches
    }

    /// Records the verified fresh auth-partitioned [`ObservedFetchRecord`]
    /// entries observed in a completed briefing version for subsequent
    /// re-briefing provenance verification.
    pub fn record_observed_fetches(
        &mut self,
        fetches: impl IntoIterator<Item = ObservedFetchRecord>,
    ) {
        self.observed_fetches.extend(fetches);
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

/// Re-validates cached [`EvidenceEnvelope`] items against `ctx.now`, provider
/// cache TTLs, provider freshness windows, same-partition prior-fetch
/// provenance, and auth-partitioned cache revocation keys before reuse during
/// live mandate re-briefing (PRD R011 / R012).
///
/// - Pre-existing `EvidenceCacheStatus::CacheHit` envelopes (e.g., served by
///   `AuthPartitionedCache`) are verified against partition key validity,
///   revocation state, `freshness_window`, and `cache_ttl`.
/// - `EvidenceCacheStatus::LiveFetch` envelopes are promoted to `CacheHit` ONLY
///   when `prior_observed_fetches` proves positive same-partition prior-fetch
///   provenance: an exact [`ObservedFetchRecord`] matching `evidence_id`, the
///   full 5-tuple [`AdapterCacheKey`]
///   `(principal_id, service_binding_id, policy_version, provider_id, canonical_query)`,
///   and `retrieved_at` was recorded in a prior completed version AND
///   `env.retrieved_at < ctx.now`. Brand-new or cross-partition `LiveFetch`
///   envelopes preserve `LiveFetch` provenance and are never falsely reported as
///   `CacheHit`.
/// - Any envelope (including a pre-existing `CacheHit`) whose observation age
///   exceeds `freshness_window` or whose cache age exceeds `cache_ttl` is
///   downgraded (`Stale` / `StaleCache`) and excluded from fresh cache reuse.
/// - Returns the verified fresh, non-`StaleCache` [`ObservedFetchRecord`]
///   entries from this batch so callers can record them into
///   [`LiveBriefingHistory::record_observed_fetches`] after completion.
pub fn validate_and_mark_reusable_envelopes<T>(
    envelopes: &mut [EvidenceEnvelope<T>],
    cache_ttl: Duration,
    freshness_window: Duration,
    prior_observed_fetches: Option<&BTreeSet<ObservedFetchRecord>>,
    barrier: &DisclosureBarrier,
    ctx: &LiveAccessContext,
) -> Result<Vec<ObservedFetchRecord>, ReauthorizationDenied> {
    let mut verified_fresh_records = Vec::new();
    let max_cache_age_secs = cache_ttl.as_secs();
    let max_obs_age_secs = freshness_window.as_secs();

    for env in envelopes.iter_mut() {
        // Validate auth-partitioned cache key fail-closed (never silently skip invalid keys).
        let key = AdapterCacheKey::new(
            &ctx.owner_principal_id,
            ctx.service_binding_id.clone(),
            ctx.policy_version,
            env.provider_id.clone(),
            env.query.clone(),
        )
        .map_err(|_| ReauthorizationDenied {
            operation_id: ctx.operation_id.clone(),
            stage: ReauthorizationStage::PreExecution,
            reason: RuntimeRevocationReason::InvalidIdentifier {
                field: "adapter_cache_key".to_string(),
            },
            current_epoch: barrier.runtime_revocation_bus().epoch(),
            checked_at: ctx.now,
        })?;

        if let Some(cache_bus) = barrier.live_cache_revocation_bus() {
            if let Err(live_reason) = cache_bus.check_key(&key) {
                return Err(ReauthorizationDenied {
                    operation_id: ctx.operation_id.clone(),
                    stage: ReauthorizationStage::PreExecution,
                    reason: map_live_cache_revocation(live_reason),
                    current_epoch: barrier.runtime_revocation_bus().epoch(),
                    checked_at: ctx.now,
                });
            }
        }

        if env.freshness_status != EvidenceFreshnessStatus::Fresh || env.payload.is_none() {
            if env.cache_status == crate::adapters::EvidenceCacheStatus::CacheHit {
                env.cache_status = crate::adapters::EvidenceCacheStatus::StaleCache;
            }
            continue;
        }
        let Some(obs_time) = env.observation_time else {
            env.freshness_status = EvidenceFreshnessStatus::Stale;
            if env.cache_status == crate::adapters::EvidenceCacheStatus::CacheHit {
                env.cache_status = crate::adapters::EvidenceCacheStatus::StaleCache;
            }
            continue;
        };

        let signed_obs_age = ctx.now.signed_duration_since(obs_time).num_seconds();
        let signed_cache_age = ctx
            .now
            .signed_duration_since(env.retrieved_at)
            .num_seconds();
        if signed_obs_age < -MAX_ENVELOPE_FUTURE_SKEW_SECS
            || signed_cache_age < -MAX_ENVELOPE_FUTURE_SKEW_SECS
        {
            env.freshness_status = EvidenceFreshnessStatus::Stale;
            if env.cache_status == crate::adapters::EvidenceCacheStatus::CacheHit {
                env.cache_status = crate::adapters::EvidenceCacheStatus::StaleCache;
            }
            continue;
        }

        let obs_age_secs = u64::try_from(signed_obs_age.max(0)).unwrap_or(u64::MAX);
        let cache_age_secs = u64::try_from(signed_cache_age.max(0)).unwrap_or(u64::MAX);
        env.staleness_seconds = Some(obs_age_secs);

        if obs_age_secs > max_obs_age_secs {
            env.freshness_status = EvidenceFreshnessStatus::Stale;
            if env.cache_status == crate::adapters::EvidenceCacheStatus::CacheHit {
                env.cache_status = crate::adapters::EvidenceCacheStatus::StaleCache;
            }
            continue;
        }

        if cache_age_secs > max_cache_age_secs {
            if env.cache_status == crate::adapters::EvidenceCacheStatus::CacheHit {
                env.cache_status = crate::adapters::EvidenceCacheStatus::StaleCache;
            }
            continue;
        }

        if env.cache_status == crate::adapters::EvidenceCacheStatus::StaleCache {
            continue;
        }

        let record = ObservedFetchRecord {
            evidence_id: env.evidence_id.clone(),
            cache_key: key,
            retrieved_at: env.retrieved_at,
        };

        if env.cache_status == crate::adapters::EvidenceCacheStatus::LiveFetch {
            if let Some(prior_fetches) = prior_observed_fetches {
                if env.retrieved_at < ctx.now && prior_fetches.contains(&record) {
                    env.cache_status = crate::adapters::EvidenceCacheStatus::CacheHit;
                }
            }
        }

        verified_fresh_records.push(record);
    }

    Ok(verified_fresh_records)
}
