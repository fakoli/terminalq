//! Versioned room mandate history and non-destructive synthesis re-briefing
//! engine (`terminalq-02-rooms:T208`, R017, D012).
//!
//! Guarantees:
//! - Saving an unchanged mandate creates NEITHER a new mandate version NOR a
//!   linked re-brief turn NOR any durable events (`changed: false`,
//!   `rebrief_status: RebriefStatus::Unchanged`).
//! - Stale `expected_revision` writes on mandate saves or re-brief requests
//!   fail closed with [`RoomConflictCode::StaleRevision`] without mutating room
//!   state or altering any in-flight turn's recorded `policy_revision` or
//!   `mandate_version_id`.
//! - Effective mandate changes require room owner authority, commit a new
//!   immutable mandate version (`version + 1`, `supersedes_artifact_id`) and
//!   start a linked re-brief turn while preserving every original synthesis,
//!   mandate, evidence item and verdict intact alongside the new version.
//! - Requesting a re-brief against any selected historical synthesis creates a
//!   linked re-brief turn (`rebrief_of_artifact_id`, `mandate_version_id`) and
//!   surfaces exact `changed_inputs` and side-by-side [`RebriefComparison`]
//!   conclusions without rewriting history.

#![forbid(unsafe_code)]

use crate::night_wire::{BriefingArtifact, EvidenceArtifact};
use crate::night_wire_mandate::{
    MandateArtifact, MandateClock, MandateConflictCode, MandateError, MandateUpdateCommand,
    MandateUpdateResult, MandateValidationFieldError, MandateVersionRecord,
    NightWireMandateCoordinator, NightWireMandateRoomState, RebriefGenerator,
    RebriefVerdictArtifact,
};
use crate::scheduler::{SchedulerClock, SystemSchedulerClock};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::RoomExecutionLimits;
use terminalq_finance::{MandateConfig, RebriefComparisonSummary};
use terminalq_store::messages::{BotRunRecord, RoomTurnRecord, TurnBudgetUsageRecord};
use terminalq_store::room_lifecycle::{
    RoomConflictCode, RoomLifecycleError, RoomLifecycleStore, is_contract_identifier,
};
use terminalq_store::turns::{RoomBotRunStatus, RoomTurnStatus, TurnStore, TurnStoreError};
use terminalq_store::tx::AtomicMutationStore;

const OP_MANDATE_SAVE: &str = "roomMandateSave";
const OP_BRIEFING_REBRIEF: &str = "roomBriefingRebrief";

// ============================================================================
// Wire-compatible records matching `contracts/openapi.yaml`
// ============================================================================

/// Wire-compatible immutable mandate version summary matching OpenAPI
/// `components.schemas.MandateVersionSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MandateVersionSummary {
    pub artifact_id: String,
    pub version: u64,
    pub revision: u64,
    pub status: String,
    pub risk_band: String,
    pub horizon: Option<String>,
    pub coverage: Option<String>,
    pub summary: String,
    pub supersedes_artifact_id: Option<String>,
    pub linked_briefing_artifact_id: Option<String>,
    pub changed_fields: Vec<String>,
    pub created_at: String,
}

/// Wire-compatible immutable mandate version list matching OpenAPI
/// `components.schemas.MandateVersionList` (descending version order).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MandateVersionList {
    pub room_id: String,
    pub current_artifact_id: Option<String>,
    pub versions: Vec<MandateVersionSummary>,
}

/// Persisted causal link connecting a selected synthesis, target mandate
/// version, linked re-brief turn, and resulting briefing artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebriefLinkRecord {
    pub rebrief_id: String,
    pub room_id: String,
    pub source_briefing_artifact_id: String,
    pub mandate_artifact_id: String,
    pub turn_id: String,
    pub result_briefing_artifact_id: Option<String>,
    pub changed_inputs: Vec<String>,
    pub created_by_principal_id: String,
    pub created_at: String,
}

/// Authoritative response matching OpenAPI `components.schemas.RoomRebriefResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomRebriefResult {
    pub turn: RoomTurnRecord,
    pub source_briefing_artifact_id: String,
    pub mandate_artifact_id: String,
    pub changed_inputs: Vec<String>,
    pub room_revision: u64,
    pub idempotent_replay: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<RebriefComparisonSummary>,
}

/// Immutable synthesis snapshot combining one briefing with its mandate,
/// verdict, and evidence for non-destructive side-by-side comparison (R017).
#[derive(Debug, Clone, PartialEq)]
pub struct SynthesisSnapshot {
    pub briefing_artifact_id: String,
    pub briefing_version: u64,
    pub briefing_status: String,
    pub supersedes_briefing_id: Option<String>,
    pub title: String,
    pub lede: String,
    pub mandate_artifact_id: String,
    pub mandate_version: u64,
    pub mandate_status: String,
    pub mandate_summary: String,
    pub risk_band: String,
    pub horizon: Option<String>,
    pub coverage: Option<String>,
    pub verdict_artifact_id: Option<String>,
    pub verdict: Option<String>,
    pub verdict_code: Option<String>,
    pub stance_label: Option<String>,
    pub move_summary: Option<String>,
    pub evidence_ids: Vec<String>,
    pub evidence: Vec<EvidenceArtifact>,
}

/// Side-by-side comparison of an original synthesis and a re-briefed version
/// proving original mandate, evidence, and verdict were never rewritten (R017).
#[derive(Debug, Clone, PartialEq)]
pub struct RebriefComparison {
    pub room_id: String,
    pub original: SynthesisSnapshot,
    pub revised: SynthesisSnapshot,
    pub changed_inputs: Vec<String>,
    pub changed_conclusions: Vec<String>,
}

/// Outcome returned by [`MandateRebriefEngine::save_mandate`].
#[derive(Debug, Clone, PartialEq)]
pub struct SaveMandateOutcome {
    pub update: MandateUpdateResult,
    pub mandate_version: MandateVersionSummary,
    pub rebrief_turn: Option<RoomTurnRecord>,
    pub rebrief_link: Option<RebriefLinkRecord>,
    pub comparison: Option<RebriefComparison>,
    pub changed_inputs: Vec<String>,
    pub idempotent_replay: bool,
}

// ============================================================================
// Commands & errors
// ============================================================================

/// Command for saving a room mandate and starting a linked re-brief turn on
/// effective changes (R017).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveMandateRequest {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub risk_band: Option<String>,
    pub horizon: Option<String>,
    pub coverage: Option<String>,
    pub expected_revision: Option<u64>,
    pub idempotency_key: IdempotencyKey,
    pub planned_bot_principal_ids: Vec<PrincipalId>,
}

/// Command matching `POST /api/v1/rooms/{room_id}/briefings/{artifact_id}/rebrief`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRebriefCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub source_briefing_artifact_id: String,
    pub mandate_artifact_id: Option<String>,
    pub expected_revision: Option<u64>,
    pub idempotency_key: IdempotencyKey,
    pub planned_bot_principal_ids: Vec<PrincipalId>,
}

/// Controlled failures returned by [`MandateRebriefEngine`].
#[derive(Debug)]
pub enum RebriefError {
    Validation(Vec<MandateValidationFieldError>),
    Conflict {
        code: RoomConflictCode,
        detail: String,
    },
    Forbidden(String),
    NotFound(String),
    Mandate(MandateError),
    RoomLifecycle(RoomLifecycleError),
    TurnStore(TurnStoreError),
    CorruptState(String),
}

impl RebriefError {
    /// Returns the closed RFC 9457 `RoomConflictProblem` code when this error
    /// maps to HTTP `409 Conflict`.
    pub fn conflict_code(&self) -> Option<RoomConflictCode> {
        match self {
            Self::Conflict { code, .. } => Some(*code),
            Self::Mandate(MandateError::Conflict { code, .. }) => Some(match code {
                MandateConflictCode::StaleRevision => RoomConflictCode::StaleRevision,
                MandateConflictCode::ConflictingIdempotencyKey => {
                    RoomConflictCode::ConflictingIdempotencyKey
                }
            }),
            _ => None,
        }
    }
}

impl fmt::Display for RebriefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(f, "rebrief validation failed ({} error(s))", errors.len())
            }
            Self::Conflict { code, detail } => {
                write!(f, "rebrief conflict ({}): {detail}", code.as_str())
            }
            Self::Forbidden(detail) => write!(f, "forbidden: {detail}"),
            Self::NotFound(detail) => write!(f, "not found: {detail}"),
            Self::Mandate(err) => err.fmt(f),
            Self::RoomLifecycle(err) => err.fmt(f),
            Self::TurnStore(err) => err.fmt(f),
            Self::CorruptState(detail) => write!(f, "corrupt rebrief state: {detail}"),
        }
    }
}

impl std::error::Error for RebriefError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Mandate(err) => Some(err),
            Self::RoomLifecycle(err) => Some(err),
            Self::TurnStore(err) => Some(err),
            _ => None,
        }
    }
}

impl From<MandateError> for RebriefError {
    fn from(value: MandateError) -> Self {
        match value {
            MandateError::Validation(errs) => Self::Validation(errs),
            MandateError::Conflict { code, detail } => Self::Conflict {
                code: match code {
                    MandateConflictCode::StaleRevision => RoomConflictCode::StaleRevision,
                    MandateConflictCode::ConflictingIdempotencyKey => {
                        RoomConflictCode::ConflictingIdempotencyKey
                    }
                },
                detail,
            },
            MandateError::RoomNotFound => Self::NotFound("room does not exist".to_owned()),
            MandateError::ActorNotRoomMember => {
                Self::Forbidden("actor is not an active member of this room".to_owned())
            }
            other => Self::Mandate(other),
        }
    }
}

impl From<RoomLifecycleError> for RebriefError {
    fn from(value: RoomLifecycleError) -> Self {
        match value {
            RoomLifecycleError::NotFound => Self::NotFound("room does not exist".to_owned()),
            RoomLifecycleError::Forbidden => {
                Self::Forbidden("principal is not permitted to access this room".to_owned())
            }
            RoomLifecycleError::RoomExpired => Self::Conflict {
                code: RoomConflictCode::RoomExpired,
                detail: "Temporary room has expired.".to_owned(),
            },
            other => Self::RoomLifecycle(other),
        }
    }
}

impl From<TurnStoreError> for RebriefError {
    fn from(value: TurnStoreError) -> Self {
        Self::TurnStore(value)
    }
}

// ============================================================================
// Internal engine state
// ============================================================================

#[derive(Debug, Clone)]
struct IdempotencySlot<T> {
    fingerprint: [u8; 32],
    room_id: String,
    result: T,
}

#[derive(Debug, Default)]
struct RebriefState {
    rebrief_turns: BTreeMap<(RoomId, String), RoomTurnRecord>,
    rebrief_links: BTreeMap<RoomId, Vec<RebriefLinkRecord>>,
    save_idem: BTreeMap<(String, String, String), IdempotencySlot<SaveMandateOutcome>>,
    rebrief_idem: BTreeMap<(String, String, String), IdempotencySlot<RoomRebriefResult>>,
    turn_seq: u64,
}

// ============================================================================
// MandateRebriefEngine
// ============================================================================

/// Versioned mandate and synthesis re-briefing coordinator (R017).
///
/// Wraps [`NightWireMandateCoordinator`] for immutable artifact storage in
/// SQLite and layers owner authorization, room lifecycle checks, no-op save
/// short-circuiting, stale `expected_revision` protection that never alters
/// in-flight turns, linked re-brief turn creation, and side-by-side synthesis
/// comparison.
#[derive(Clone)]
pub struct MandateRebriefEngine {
    store: AtomicMutationStore,
    mandate_coordinator: NightWireMandateCoordinator,
    lifecycle_store: Option<RoomLifecycleStore>,
    turn_store: Option<TurnStore>,
    clock: Arc<dyn SchedulerClock>,
    state: Arc<Mutex<RebriefState>>,
}

impl MandateRebriefEngine {
    pub fn new(store: AtomicMutationStore) -> Self {
        let mandate_coordinator = NightWireMandateCoordinator::new(store.clone());
        Self {
            store,
            mandate_coordinator,
            lifecycle_store: None,
            turn_store: None,
            clock: Arc::new(SystemSchedulerClock),
            state: Arc::new(Mutex::new(RebriefState::default())),
        }
    }

    pub fn with_components(
        store: AtomicMutationStore,
        generator: Arc<dyn RebriefGenerator>,
        mandate_clock: Arc<dyn MandateClock>,
        scheduler_clock: Arc<dyn SchedulerClock>,
    ) -> Self {
        let mandate_coordinator = NightWireMandateCoordinator::new(store.clone())
            .with_generator(generator)
            .with_clock(mandate_clock);
        Self {
            store,
            mandate_coordinator,
            lifecycle_store: None,
            turn_store: None,
            clock: scheduler_clock,
            state: Arc::new(Mutex::new(RebriefState::default())),
        }
    }

    pub fn with_lifecycle_store(mut self, lifecycle_store: RoomLifecycleStore) -> Self {
        self.lifecycle_store = Some(lifecycle_store);
        self
    }

    pub fn with_turn_store(mut self, turn_store: TurnStore) -> Self {
        self.turn_store = Some(turn_store);
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn SchedulerClock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn mandate_coordinator(&self) -> &NightWireMandateCoordinator {
        &self.mandate_coordinator
    }

    /// Seeds the initial immutable v1 mandate and synthesis for a room.
    pub async fn seed_initial_mandate(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        config: MandateConfig,
        idempotency_key: &IdempotencyKey,
    ) -> Result<MandateUpdateResult, RebriefError> {
        self.authorize_owner_write(room_id, actor_principal_id)
            .await?;
        self.mandate_coordinator
            .seed_initial_mandate(
                room_id.as_str(),
                actor_principal_id.as_str(),
                config,
                idempotency_key.as_str(),
            )
            .await
            .map_err(RebriefError::from)
    }

    /// Lists all immutable mandate versions for a room in descending version
    /// order (`GET /api/v1/rooms/{room_id}/mandate/versions`, R017).
    pub async fn list_mandate_versions(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
    ) -> Result<MandateVersionList, RebriefError> {
        self.authorize_room_read(room_id, actor_principal_id)
            .await?;
        let room_state = self
            .mandate_coordinator
            .room_state(room_id.as_str(), actor_principal_id.as_str())
            .await?;
        let summaries = build_mandate_version_summaries(&room_state);
        let current_artifact_id = summaries
            .iter()
            .find(|v| v.status == "current")
            .map(|v| v.artifact_id.clone());
        Ok(MandateVersionList {
            room_id: room_id.as_str().to_owned(),
            current_artifact_id,
            versions: summaries,
        })
    }

    /// Saves a room mandate with strict owner authorization, optimistic
    /// concurrency (`expected_revision`), no-op short-circuiting, and linked
    /// re-brief turn creation on effective change (R017).
    ///
    /// - Saving an unchanged mandate creates NEITHER a new mandate version NOR
    ///   a new turn NOR any durable events.
    /// - A stale `expected_revision` fails closed with `StaleRevision` without
    ///   mutating committed state or altering any in-flight turn's recorded
    ///   `policy_revision` or `mandate_version_id`.
    /// - An effective change creates an immutable mandate version (`version + 1`)
    ///   and a linked re-brief turn preserving the original synthesis, mandate,
    ///   evidence, and verdict alongside the new version.
    pub async fn save_mandate(
        &self,
        req: SaveMandateRequest,
    ) -> Result<SaveMandateOutcome, RebriefError> {
        let fingerprint = fingerprint_save_mandate(&req);
        let idem_key = (
            req.actor_principal_id.as_str().to_owned(),
            OP_MANDATE_SAVE.to_owned(),
            req.idempotency_key.as_str().to_owned(),
        );

        {
            let guard = self.lock_state();
            if let Some(existing) = guard.save_idem.get(&idem_key) {
                if existing.fingerprint != fingerprint || existing.room_id != req.room_id.as_str() {
                    return Err(RebriefError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                        detail: "Idempotency key was reused with a different mandate save payload."
                            .to_owned(),
                    });
                }
                let mut replayed = existing.result.clone();
                replayed.idempotent_replay = true;
                return Ok(replayed);
            }
        }

        let room_meta = self
            .authorize_owner_write(&req.room_id, &req.actor_principal_id)
            .await?;
        validate_planned_bots(&room_meta, &req.planned_bot_principal_ids)?;

        let prior_state = self
            .mandate_coordinator
            .room_state(req.room_id.as_str(), req.actor_principal_id.as_str())
            .await?;
        let prior_mandate = prior_state.current_mandate().cloned();
        let prior_briefing = prior_state.current_briefing().cloned();

        let update = self
            .mandate_coordinator
            .update_mandate(MandateUpdateCommand {
                room_id: req.room_id.as_str().to_owned(),
                actor_principal_id: req.actor_principal_id.as_str().to_owned(),
                risk_band: req.risk_band.clone(),
                horizon: req.horizon.clone(),
                coverage: req.coverage.clone(),
                expected_revision: req.expected_revision,
                idempotency_key: Some(req.idempotency_key.as_str().to_owned()),
            })
            .await?;

        let post_state = self
            .mandate_coordinator
            .room_state(req.room_id.as_str(), req.actor_principal_id.as_str())
            .await?;
        let summaries = build_mandate_version_summaries(&post_state);
        let current_summary = summaries
            .iter()
            .find(|v| v.artifact_id == update.mandate.artifact_id)
            .cloned()
            .unwrap_or_else(|| MandateVersionSummary {
                artifact_id: update.mandate.artifact_id.clone(),
                version: 1,
                revision: update.mandate.revision,
                status: update.mandate.status.clone(),
                risk_band: update.mandate.risk_band.clone(),
                horizon: update.mandate.horizon.clone(),
                coverage: update.mandate.coverage.clone(),
                summary: update
                    .mandate
                    .summary
                    .clone()
                    .unwrap_or_else(|| update.mandate.mandate_text.clone()),
                supersedes_artifact_id: update.superseded_artifact_id.clone(),
                linked_briefing_artifact_id: update.briefing_artifact_id.clone(),
                changed_fields: Vec::new(),
                created_at: update.mandate.created_at.clone(),
            });

        // No-op save: creates NEITHER a new mandate version NOR a turn!
        if !update.changed {
            return Ok(SaveMandateOutcome {
                update,
                mandate_version: current_summary,
                rebrief_turn: None,
                rebrief_link: None,
                comparison: None,
                changed_inputs: Vec::new(),
                idempotent_replay: false,
            });
        }

        let changed_inputs = match prior_mandate.as_ref() {
            Some(prev) => diff_mandate_inputs(&prev.mandate, &update.mandate),
            None => vec![format!(
                "initial_mandate: {}",
                update
                    .mandate
                    .summary
                    .as_deref()
                    .unwrap_or(&update.mandate.mandate_text)
            )],
        };

        let now = self.clock.now_rfc3339();
        let source_briefing_id = prior_briefing
            .as_ref()
            .map(|b| b.artifact_id.clone())
            .or_else(|| update.briefing_artifact_id.clone())
            .unwrap_or_else(|| update.mandate.artifact_id.clone());

        let (turn, link) = self.record_linked_rebrief_turn(
            &req.room_id,
            &req.actor_principal_id,
            &source_briefing_id,
            &update.mandate.artifact_id,
            update.briefing_artifact_id.as_deref(),
            &changed_inputs,
            &req.planned_bot_principal_ids,
            &room_meta,
            post_state.last_event_sequence.max(0) as u64,
            &now,
        );

        let comparison = match (
            prior_briefing.as_ref(),
            update.briefing_artifact_id.as_deref(),
        ) {
            (Some(orig_b), Some(new_bid)) if orig_b.artifact_id != new_bid => {
                build_rebrief_comparison(&post_state, &orig_b.artifact_id, new_bid).ok()
            }
            _ => None,
        };

        let outcome = SaveMandateOutcome {
            update,
            mandate_version: current_summary,
            rebrief_turn: Some(turn),
            rebrief_link: Some(link),
            comparison,
            changed_inputs,
            idempotent_replay: false,
        };

        let mut guard = self.lock_state();
        guard.save_idem.insert(
            idem_key,
            IdempotencySlot {
                fingerprint,
                room_id: req.room_id.as_str().to_owned(),
                result: outcome.clone(),
            },
        );
        Ok(outcome)
    }

    /// Starts a linked re-brief turn against a selected historical synthesis
    /// under the current or specified immutable mandate version without
    /// rewriting the original briefing, mandate, evidence, or verdict
    /// (`POST /api/v1/rooms/{room_id}/briefings/{artifact_id}/rebrief`, R017).
    pub async fn request_rebrief(
        &self,
        cmd: RequestRebriefCommand,
    ) -> Result<RoomRebriefResult, RebriefError> {
        if !is_contract_identifier(&cmd.source_briefing_artifact_id) {
            return Err(RebriefError::Validation(vec![
                MandateValidationFieldError {
                    field: "source_briefing_artifact_id".to_owned(),
                    code: "invalid_identifier".to_owned(),
                    message:
                        "Source briefing identifier must match the contract identifier pattern."
                            .to_owned(),
                },
            ]));
        }
        if let Some(mid) = cmd.mandate_artifact_id.as_deref() {
            if !is_contract_identifier(mid) {
                return Err(RebriefError::Validation(vec![
                    MandateValidationFieldError {
                        field: "mandate_artifact_id".to_owned(),
                        code: "invalid_identifier".to_owned(),
                        message: "Mandate identifier must match the contract identifier pattern."
                            .to_owned(),
                    },
                ]));
            }
        }

        let fingerprint = fingerprint_request_rebrief(&cmd);
        let idem_key = (
            cmd.actor_principal_id.as_str().to_owned(),
            OP_BRIEFING_REBRIEF.to_owned(),
            cmd.idempotency_key.as_str().to_owned(),
        );

        {
            let guard = self.lock_state();
            if let Some(existing) = guard.rebrief_idem.get(&idem_key) {
                if existing.fingerprint != fingerprint || existing.room_id != cmd.room_id.as_str() {
                    return Err(RebriefError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                        detail: "Idempotency key was reused with a different re-brief payload."
                            .to_owned(),
                    });
                }
                let mut replayed = existing.result.clone();
                replayed.idempotent_replay = true;
                return Ok(replayed);
            }
        }

        let room_meta = self
            .authorize_rebrief_write(&cmd.room_id, &cmd.actor_principal_id)
            .await?;
        validate_planned_bots(&room_meta, &cmd.planned_bot_principal_ids)?;

        let room_state = self
            .mandate_coordinator
            .room_state(cmd.room_id.as_str(), cmd.actor_principal_id.as_str())
            .await?;

        if let Some(expected) = cmd.expected_revision {
            if expected != room_state.room_revision {
                return Err(RebriefError::Conflict {
                    code: RoomConflictCode::StaleRevision,
                    detail: format!(
                        "stale room revision: expected {expected}, actual {}",
                        room_state.room_revision
                    ),
                });
            }
        }

        let source_briefing = room_state
            .briefings
            .iter()
            .find(|b| b.artifact_id == cmd.source_briefing_artifact_id)
            .ok_or_else(|| {
                RebriefError::NotFound(format!(
                    "briefing {} does not exist in room {}",
                    cmd.source_briefing_artifact_id, cmd.room_id
                ))
            })?;

        let target_mandate = match cmd.mandate_artifact_id.as_deref() {
            Some(mid) => room_state
                .mandates
                .iter()
                .find(|m| m.mandate.artifact_id == mid)
                .ok_or_else(|| {
                    RebriefError::NotFound(format!(
                        "mandate {} does not exist in room {}",
                        mid, cmd.room_id
                    ))
                })?,
            None => room_state.current_mandate().ok_or_else(|| {
                RebriefError::NotFound(format!("room {} has no active mandate", cmd.room_id))
            })?,
        };

        let source_mandate = find_mandate_for_briefing(&room_state, source_briefing);
        let mut changed_inputs = match source_mandate {
            Some(src) => diff_mandate_inputs(&src.mandate, &target_mandate.mandate),
            None => Vec::new(),
        };
        if changed_inputs.is_empty() {
            changed_inputs.push(format!(
                "mandate_v{}: {}",
                target_mandate.version,
                target_mandate
                    .mandate
                    .summary
                    .as_deref()
                    .unwrap_or(&target_mandate.mandate.mandate_text)
            ));
        }

        let matching_result_briefing = room_state
            .briefings
            .iter()
            .rev()
            .find(|b| b.version == target_mandate.version)
            .map(|b| b.artifact_id.clone());

        let now = self.clock.now_rfc3339();
        let (turn, _link) = self.record_linked_rebrief_turn(
            &cmd.room_id,
            &cmd.actor_principal_id,
            &cmd.source_briefing_artifact_id,
            &target_mandate.mandate.artifact_id,
            matching_result_briefing.as_deref(),
            &changed_inputs,
            &cmd.planned_bot_principal_ids,
            &room_meta,
            room_state.last_event_sequence.max(0) as u64,
            &now,
        );

        let result = RoomRebriefResult {
            turn,
            source_briefing_artifact_id: cmd.source_briefing_artifact_id,
            mandate_artifact_id: target_mandate.mandate.artifact_id.clone(),
            changed_inputs,
            room_revision: room_state.room_revision,
            idempotent_replay: false,
            comparison: None,
        };

        let mut guard = self.lock_state();
        guard.rebrief_idem.insert(
            idem_key,
            IdempotencySlot {
                fingerprint,
                room_id: cmd.room_id.as_str().to_owned(),
                result: result.clone(),
            },
        );
        Ok(result)
    }

    /// Builds a non-destructive side-by-side comparison of an original
    /// synthesis and a revised synthesis, including changed inputs and changed
    /// conclusions alongside both intact mandates, evidence lists and verdicts.
    pub async fn compare_syntheses(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        original_briefing_id: &str,
        revised_briefing_id: &str,
    ) -> Result<RebriefComparison, RebriefError> {
        self.authorize_room_read(room_id, actor_principal_id)
            .await?;
        let room_state = self
            .mandate_coordinator
            .room_state(room_id.as_str(), actor_principal_id.as_str())
            .await?;
        build_rebrief_comparison(&room_state, original_briefing_id, revised_briefing_id)
    }

    /// Lists all linked re-brief turns recorded for a room.
    pub fn list_rebrief_turns(&self, room_id: &RoomId) -> Vec<RoomTurnRecord> {
        let guard = self.lock_state();
        guard
            .rebrief_turns
            .iter()
            .filter(|((rid, _), _)| rid == room_id)
            .map(|(_, turn)| turn.clone())
            .collect()
    }

    /// Lists all causal re-brief links recorded for a room.
    pub fn list_rebrief_links(&self, room_id: &RoomId) -> Vec<RebriefLinkRecord> {
        let guard = self.lock_state();
        guard
            .rebrief_links
            .get(room_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Verifies that an in-flight turn's recorded `policy_revision` and
    /// `mandate_version_id` in [`TurnStore`] remain unchanged after mandate
    /// operations.
    pub async fn inspect_turn_policy_snapshot(
        &self,
        room_id: &RoomId,
        turn_id: &str,
    ) -> Result<(u64, Option<String>), RebriefError> {
        let Some(turn_store) = self.turn_store.as_ref() else {
            return Err(RebriefError::NotFound(
                "no TurnStore attached to MandateRebriefEngine".to_owned(),
            ));
        };
        let now = self.clock.now_rfc3339();
        let snap = turn_store
            .get_scheduler_turn(room_id, turn_id, &now)
            .await?;
        Ok((snap.turn.policy_revision, snap.turn.mandate_version_id))
    }

    #[allow(clippy::too_many_arguments)]
    fn record_linked_rebrief_turn(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        source_briefing_id: &str,
        mandate_artifact_id: &str,
        result_briefing_id: Option<&str>,
        changed_inputs: &[String],
        planned_bots: &[PrincipalId],
        room_meta: &AuthorizedRoomPolicyMeta,
        input_cutoff_seq: u64,
        now: &str,
    ) -> (RoomTurnRecord, RebriefLinkRecord) {
        let mut guard = self.lock_state();
        guard.turn_seq += 1;
        let seq = guard.turn_seq;
        let turn_id = format!("trn_rebrief_{seq:06}");
        let rebrief_id = format!("rbr_{seq:06}");
        let trigger_id = format!("ctb_rebrief_{seq:06}");

        let effective_bots: Vec<PrincipalId> = if planned_bots.is_empty() {
            room_meta.default_bot_ids.clone()
        } else {
            planned_bots.to_vec()
        };

        let mut runs = Vec::with_capacity(effective_bots.len());
        let mut planned_ids = Vec::with_capacity(effective_bots.len());
        for (idx, bot_id) in effective_bots.iter().enumerate() {
            let display_name = room_meta
                .bot_display_names
                .get(bot_id)
                .cloned()
                .unwrap_or_else(|| bot_id.as_str().to_owned());
            planned_ids.push(bot_id.as_str().to_owned());
            runs.push(BotRunRecord {
                run_id: format!("run_rebrief_{seq:06}_{}", idx + 1),
                turn_id: turn_id.clone(),
                room_id: room_id.as_str().to_owned(),
                bot_principal_id: bot_id.as_str().to_owned(),
                bot_display_name: display_name,
                status: RoomBotRunStatus::Queued.as_str().to_owned(),
                revision: 1,
                execution_generation: 1,
                queue_position: Some(1),
                parent_run_id: None,
                hop_depth: 0,
                input_cutoff_seq,
                contribution_id: None,
                failure_reason: None,
                tool_calls_used: 0,
                tokens_used: 0,
                started_at: None,
                completed_at: None,
                created_at: now.to_owned(),
            });
        }

        let limits = room_meta.execution_limits;
        let planned_u32 = u32::try_from(runs.len()).unwrap_or(u32::MAX);
        let turn = RoomTurnRecord {
            turn_id: turn_id.clone(),
            room_id: room_id.as_str().to_owned(),
            revision: 1,
            initiator_principal_id: actor_principal_id.as_str().to_owned(),
            trigger_contribution_id: trigger_id.clone(),
            root_contribution_id: trigger_id,
            status: RoomTurnStatus::Queued.as_str().to_owned(),
            input_cutoff_seq,
            policy_revision: room_meta.policy_revision,
            roster_revision: room_meta.roster_revision,
            mandate_version_id: Some(mandate_artifact_id.to_owned()),
            rebrief_of_artifact_id: Some(source_briefing_id.to_owned()),
            planned_bot_principal_ids: planned_ids,
            runs,
            handoffs: Vec::new(),
            missing_contributions: Vec::new(),
            budget_usage: TurnBudgetUsageRecord {
                bot_replies_used: planned_u32,
                max_bot_replies: limits.max_bot_replies_per_message(),
                max_hop_depth_used: 0,
                max_handoff_hops: limits.max_handoff_hops(),
                runs_used: planned_u32,
                max_runs: limits.max_runs_per_turn(),
                tool_calls_used: 0,
                max_tool_calls: limits.max_tool_calls_per_turn(),
                tokens_used: 0,
                token_budget: limits.token_budget(),
                elapsed_ms: 0,
                run_timeout_seconds: limits.run_timeout_seconds(),
            },
            coordinator_synthesis_contribution_id: None,
            created_at: now.to_owned(),
            updated_at: now.to_owned(),
            settled_at: None,
            wall_time_ms: Some(0),
            convened_display: None,
            thread_summary: None,
        };

        let link = RebriefLinkRecord {
            rebrief_id,
            room_id: room_id.as_str().to_owned(),
            source_briefing_artifact_id: source_briefing_id.to_owned(),
            mandate_artifact_id: mandate_artifact_id.to_owned(),
            turn_id: turn_id.clone(),
            result_briefing_artifact_id: result_briefing_id.map(str::to_owned),
            changed_inputs: changed_inputs.to_vec(),
            created_by_principal_id: actor_principal_id.as_str().to_owned(),
            created_at: now.to_owned(),
        };

        guard
            .rebrief_turns
            .insert((room_id.clone(), turn_id), turn.clone());
        guard
            .rebrief_links
            .entry(room_id.clone())
            .or_default()
            .push(link.clone());

        (turn, link)
    }

    async fn authorize_room_read(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
    ) -> Result<(), RebriefError> {
        if let Some(lifecycle) = self.lifecycle_store.as_ref() {
            let now = self.clock.now_rfc3339();
            let _ = lifecycle
                .get_room_detail(actor_principal_id, room_id, &now)
                .await?;
            return Ok(());
        }
        let _ = self
            .store
            .authorized_room_metadata(room_id, actor_principal_id)
            .await
            .map_err(|_| RebriefError::Forbidden("actor is not a room member".to_owned()))?;
        Ok(())
    }

    async fn authorize_owner_write(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
    ) -> Result<AuthorizedRoomPolicyMeta, RebriefError> {
        if let Some(lifecycle) = self.lifecycle_store.as_ref() {
            let now = self.clock.now_rfc3339();
            let detail = lifecycle
                .get_room_detail(actor_principal_id, room_id, &now)
                .await?;
            ensure_room_status_active(&detail.policy.room_status)?;
            if detail.room.owner_principal_id != actor_principal_id.as_str() {
                return Err(RebriefError::Forbidden(format!(
                    "only the room owner may save mandate changes for room {room_id}"
                )));
            }
            return Ok(AuthorizedRoomPolicyMeta::from_room_detail(&detail));
        }

        let metadata = self
            .store
            .authorized_room_metadata(room_id, actor_principal_id)
            .await
            .map_err(|_| RebriefError::Forbidden("actor is not a room member".to_owned()))?;
        if metadata.owner_principal_id() != actor_principal_id {
            return Err(RebriefError::Forbidden(format!(
                "only the room owner may save mandate changes for room {room_id}"
            )));
        }
        Ok(AuthorizedRoomPolicyMeta::default())
    }

    async fn authorize_rebrief_write(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
    ) -> Result<AuthorizedRoomPolicyMeta, RebriefError> {
        if let Some(lifecycle) = self.lifecycle_store.as_ref() {
            let now = self.clock.now_rfc3339();
            let detail = lifecycle
                .get_room_detail(actor_principal_id, room_id, &now)
                .await?;
            ensure_room_status_active(&detail.policy.room_status)?;
            let is_allowed = detail.members.iter().any(|m| {
                m.principal_id == actor_principal_id.as_str()
                    && m.status == "active"
                    && m.kind == "human"
                    && matches!(m.room_role.as_str(), "owner" | "member")
            });
            if !is_allowed {
                return Err(RebriefError::Forbidden(format!(
                    "principal {actor_principal_id} is not allowed to request a re-brief in room {room_id}"
                )));
            }
            return Ok(AuthorizedRoomPolicyMeta::from_room_detail(&detail));
        }

        let _ = self
            .store
            .authorized_room_metadata(room_id, actor_principal_id)
            .await
            .map_err(|_| RebriefError::Forbidden("actor is not a room member".to_owned()))?;
        Ok(AuthorizedRoomPolicyMeta::default())
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, RebriefState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

// ============================================================================
// Pure comparison & diff helpers
// ============================================================================

#[derive(Debug, Clone, Default)]
struct AuthorizedRoomPolicyMeta {
    policy_revision: u64,
    roster_revision: u64,
    execution_limits: RoomExecutionLimits,
    default_bot_ids: Vec<PrincipalId>,
    bot_display_names: BTreeMap<PrincipalId, String>,
}

impl AuthorizedRoomPolicyMeta {
    fn from_room_detail(detail: &terminalq_store::room_lifecycle::RoomDetailRecord) -> Self {
        let lim = &detail.policy.execution_limits;
        let execution_limits = RoomExecutionLimits::new(
            lim.max_active_turns_per_bot,
            lim.max_bot_replies_per_message,
            lim.max_handoff_hops,
            lim.max_runs_per_turn,
            lim.max_tool_calls_per_turn,
            lim.token_budget,
            lim.run_timeout_seconds,
        )
        .unwrap_or_default();

        let mut default_bot_ids = Vec::new();
        let mut bot_display_names = BTreeMap::new();
        for member in &detail.members {
            if member.kind == "bot" && member.status == "active" {
                if let Ok(pid) = PrincipalId::parse(&member.principal_id) {
                    bot_display_names.insert(pid.clone(), member.display_name.clone());
                    default_bot_ids.push(pid);
                }
            }
        }
        // Bound default planned bots by room direct reply ceiling (D007).
        default_bot_ids.truncate(execution_limits.max_bot_replies_per_message() as usize);

        Self {
            policy_revision: detail.policy.policy_revision,
            roster_revision: detail.policy.roster_revision,
            execution_limits,
            default_bot_ids,
            bot_display_names,
        }
    }
}

fn ensure_room_status_active(status: &str) -> Result<(), RebriefError> {
    match status {
        "active" => Ok(()),
        "archived" => Err(RebriefError::Conflict {
            code: RoomConflictCode::RoomReadOnly,
            detail: "Archived rooms are read-only and reject mandate changes or re-briefs."
                .to_owned(),
        }),
        "expired" => Err(RebriefError::Conflict {
            code: RoomConflictCode::RoomExpired,
            detail: "Temporary room has expired.".to_owned(),
        }),
        _ => Err(RebriefError::CorruptState(format!(
            "unknown room_status {status:?}"
        ))),
    }
}

/// Builds immutable [`MandateVersionSummary`] records in descending version
/// order, pairing each mandate version with its changed fields and linked
/// briefing artifact identifier.
pub fn build_mandate_version_summaries(
    state: &NightWireMandateRoomState,
) -> Vec<MandateVersionSummary> {
    let mut asc = Vec::with_capacity(state.mandates.len());
    for (idx, record) in state.mandates.iter().enumerate() {
        let changed_fields = if idx == 0 {
            Vec::new()
        } else {
            diff_mandate_field_names(&state.mandates[idx - 1].mandate, &record.mandate)
        };
        let linked_briefing_artifact_id = state
            .briefings
            .iter()
            .find(|b| b.version == record.version)
            .map(|b| b.artifact_id.clone());
        asc.push(MandateVersionSummary {
            artifact_id: record.mandate.artifact_id.clone(),
            version: record.version,
            revision: record.mandate.revision,
            status: record.mandate.status.clone(),
            risk_band: record.mandate.risk_band.clone(),
            horizon: record.mandate.horizon.clone(),
            coverage: record.mandate.coverage.clone(),
            summary: record
                .mandate
                .summary
                .clone()
                .unwrap_or_else(|| record.mandate.mandate_text.clone()),
            supersedes_artifact_id: record.supersedes.clone(),
            linked_briefing_artifact_id,
            changed_fields,
            created_at: record.mandate.created_at.clone(),
        });
    }
    asc.reverse();
    asc
}

/// Computes exact changed field names between two mandate versions.
pub fn diff_mandate_field_names(prior: &MandateArtifact, next: &MandateArtifact) -> Vec<String> {
    let mut fields = Vec::new();
    if prior.risk_band != next.risk_band {
        fields.push("risk_band".to_owned());
    }
    if prior.horizon != next.horizon {
        fields.push("horizon".to_owned());
    }
    if prior.coverage != next.coverage {
        fields.push("coverage".to_owned());
    }
    fields
}

/// Computes human-readable changed-input lines between two mandate versions
/// bounded to OpenAPI `RoomRebriefResult.changed_inputs` (`<= 200` chars each).
pub fn diff_mandate_inputs(prior: &MandateArtifact, next: &MandateArtifact) -> Vec<String> {
    let mut diffs = Vec::new();
    if prior.risk_band != next.risk_band {
        diffs.push(format!(
            "risk_band: {} ({}) -> {} ({})",
            prior.risk_band, prior.cap.cap_label, next.risk_band, next.cap.cap_label
        ));
    }
    if prior.horizon != next.horizon {
        diffs.push(format!(
            "horizon: {} -> {}",
            prior.horizon.as_deref().unwrap_or("unspecified"),
            next.horizon.as_deref().unwrap_or("unspecified"),
        ));
    }
    if prior.coverage != next.coverage {
        diffs.push(format!(
            "coverage: {} -> {}",
            prior.coverage.as_deref().unwrap_or("unspecified"),
            next.coverage.as_deref().unwrap_or("unspecified"),
        ));
    }
    diffs
}

fn find_mandate_for_briefing<'a>(
    state: &'a NightWireMandateRoomState,
    briefing: &BriefingArtifact,
) -> Option<&'a MandateVersionRecord> {
    state
        .mandates
        .iter()
        .find(|m| m.version == briefing.version)
        .or_else(|| state.mandates.first())
}

fn find_verdict_for_briefing<'a>(
    state: &'a NightWireMandateRoomState,
    briefing: &BriefingArtifact,
) -> Option<&'a RebriefVerdictArtifact> {
    let suffix = briefing
        .artifact_id
        .strip_prefix("brief_nw_")
        .unwrap_or_default();
    if !suffix.is_empty() {
        let expected_id = format!("verdict_nw_{suffix}");
        if let Some(found) = state.verdicts.iter().find(|v| v.artifact_id == expected_id) {
            return Some(found);
        }
    }
    let idx = briefing.version.saturating_sub(1) as usize;
    state.verdicts.get(idx)
}

fn find_evidence_for_briefing(
    state: &NightWireMandateRoomState,
    briefing: &BriefingArtifact,
) -> Vec<EvidenceArtifact> {
    let suffix = briefing
        .artifact_id
        .strip_prefix("brief_nw_")
        .unwrap_or_default();
    if !suffix.is_empty() {
        let matching: Vec<EvidenceArtifact> = state
            .evidence
            .iter()
            .filter(|e| e.evidence_id.ends_with(suffix))
            .cloned()
            .collect();
        if !matching.is_empty() {
            return matching;
        }
    }
    let mut linked_ids = std::collections::BTreeSet::new();
    for contrib in &state.contributions {
        if briefing.contribution_ids.contains(&contrib.contribution_id) {
            for eid in &contrib.evidence_ids {
                linked_ids.insert(eid.as_str());
            }
        }
    }
    state
        .evidence
        .iter()
        .filter(|e| linked_ids.contains(e.evidence_id.as_str()))
        .cloned()
        .collect()
}

fn build_synthesis_snapshot(
    state: &NightWireMandateRoomState,
    briefing_id: &str,
) -> Result<SynthesisSnapshot, RebriefError> {
    let briefing = state
        .briefings
        .iter()
        .find(|b| b.artifact_id == briefing_id)
        .ok_or_else(|| {
            RebriefError::NotFound(format!(
                "briefing {briefing_id} not found in room {}",
                state.room_id
            ))
        })?;
    let mandate = find_mandate_for_briefing(state, briefing).ok_or_else(|| {
        RebriefError::CorruptState(format!(
            "no mandate version found for briefing {briefing_id}"
        ))
    })?;
    let verdict = find_verdict_for_briefing(state, briefing);
    let evidence = find_evidence_for_briefing(state, briefing);
    let evidence_ids = evidence.iter().map(|e| e.evidence_id.clone()).collect();

    Ok(SynthesisSnapshot {
        briefing_artifact_id: briefing.artifact_id.clone(),
        briefing_version: briefing.version,
        briefing_status: briefing.status.clone(),
        supersedes_briefing_id: briefing.supersedes.clone(),
        title: briefing.title.clone(),
        lede: briefing.lede.clone(),
        mandate_artifact_id: mandate.mandate.artifact_id.clone(),
        mandate_version: mandate.version,
        mandate_status: mandate.mandate.status.clone(),
        mandate_summary: mandate
            .mandate
            .summary
            .clone()
            .unwrap_or_else(|| mandate.mandate.mandate_text.clone()),
        risk_band: mandate.mandate.risk_band.clone(),
        horizon: mandate.mandate.horizon.clone(),
        coverage: mandate.mandate.coverage.clone(),
        verdict_artifact_id: verdict.map(|v| v.artifact_id.clone()),
        verdict: verdict.map(|v| v.verdict.clone()),
        verdict_code: verdict.map(|v| v.verdict_code.clone()),
        stance_label: verdict.and_then(|v| v.stance_label.clone()),
        move_summary: verdict.and_then(|v| v.move_summary.clone()),
        evidence_ids,
        evidence,
    })
}

/// Builds a side-by-side [`RebriefComparison`] from durable room state without
/// mutating either synthesis version.
pub fn build_rebrief_comparison(
    state: &NightWireMandateRoomState,
    original_briefing_id: &str,
    revised_briefing_id: &str,
) -> Result<RebriefComparison, RebriefError> {
    let original = build_synthesis_snapshot(state, original_briefing_id)?;
    let revised = build_synthesis_snapshot(state, revised_briefing_id)?;

    let orig_mandate = state
        .mandates
        .iter()
        .find(|m| m.mandate.artifact_id == original.mandate_artifact_id);
    let rev_mandate = state
        .mandates
        .iter()
        .find(|m| m.mandate.artifact_id == revised.mandate_artifact_id);
    let changed_inputs = match (orig_mandate, rev_mandate) {
        (Some(a), Some(b)) => diff_mandate_inputs(&a.mandate, &b.mandate),
        _ => Vec::new(),
    };

    let mut changed_conclusions = Vec::new();
    if original.verdict_code != revised.verdict_code {
        changed_conclusions.push(format!(
            "verdict: {} -> {}",
            original.verdict_code.as_deref().unwrap_or("none"),
            revised.verdict_code.as_deref().unwrap_or("none"),
        ));
    }
    if original.stance_label != revised.stance_label {
        changed_conclusions.push(format!(
            "stance: {} -> {}",
            original.stance_label.as_deref().unwrap_or("none"),
            revised.stance_label.as_deref().unwrap_or("none"),
        ));
    }
    if original.move_summary != revised.move_summary {
        changed_conclusions.push(format!(
            "move: {} -> {}",
            original.move_summary.as_deref().unwrap_or("none"),
            revised.move_summary.as_deref().unwrap_or("none"),
        ));
    }
    if original.title != revised.title {
        changed_conclusions.push(format!("headline: {} -> {}", original.title, revised.title));
    }

    Ok(RebriefComparison {
        room_id: state.room_id.clone(),
        original,
        revised,
        changed_inputs,
        changed_conclusions,
    })
}

fn fingerprint_save_mandate(req: &SaveMandateRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(OP_MANDATE_SAVE.as_bytes());
    hasher.update(b"\0");
    hasher.update(req.room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.risk_band.as_deref().unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(req.horizon.as_deref().unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(req.coverage.as_deref().unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(req.expected_revision.unwrap_or(u64::MAX).to_le_bytes());
    for bot in &req.planned_bot_principal_ids {
        hasher.update(bot.as_str().as_bytes());
        hasher.update(b",");
    }
    hasher.finalize().into()
}

fn fingerprint_request_rebrief(cmd: &RequestRebriefCommand) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(OP_BRIEFING_REBRIEF.as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.source_briefing_artifact_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.mandate_artifact_id.as_deref().unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.expected_revision.unwrap_or(u64::MAX).to_le_bytes());
    for bot in &cmd.planned_bot_principal_ids {
        hasher.update(bot.as_str().as_bytes());
        hasher.update(b",");
    }
    hasher.finalize().into()
}

fn validate_planned_bots(
    room_meta: &AuthorizedRoomPolicyMeta,
    planned_bots: &[PrincipalId],
) -> Result<(), RebriefError> {
    if planned_bots.is_empty() {
        return Ok(());
    }
    let count = u32::try_from(planned_bots.len()).unwrap_or(u32::MAX);
    if count > room_meta.execution_limits.max_bot_replies_per_message() {
        return Err(RebriefError::Conflict {
            code: RoomConflictCode::BudgetExceeded,
            detail: format!(
                "planned re-brief bot count ({count}) exceeds room ceiling ({})",
                room_meta.execution_limits.max_bot_replies_per_message()
            ),
        });
    }
    if !room_meta.bot_display_names.is_empty() {
        for bot in planned_bots {
            if !room_meta.bot_display_names.contains_key(bot) {
                return Err(RebriefError::Forbidden(format!(
                    "planned re-brief target {bot} is not an active bot in this room"
                )));
            }
        }
    }
    Ok(())
}
