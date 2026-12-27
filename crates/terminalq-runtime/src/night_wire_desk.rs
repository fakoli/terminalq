//! Night Wire 5-agent synthetic desk runtime, starter routing, separated `@agent`
//! addressing, scenario-aware mandate re-briefing, and authoritative snapshot enrichment
//! (PRD R008–R010, D001–D010).
//!
//! Persists all Night Wire desk submissions, attributed contributions (`message`,
//! `dispatch`, `synthesis`), versioned artifacts (`BriefingArtifact`,
//! `MandateArtifact`, `BookArtifact`, `LedgerArtifact`, `VerdictArtifact`), and
//! evidence atomically over `terminalq-store`'s `AtomicMutationStore` using a
//! storage representation 100% interoperable with [`crate::night_wire_mandate`].

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_finance::{
    Coverage, DispatchStance, DissentLabel, EvidenceSourceKind, Horizon, MandateConfig,
    NightWireAgent, ParticipantActivity, ParticipantActivityStatus, ProvenanceStatus,
    RebriefComparisonMetadata, RebriefComparisonSummary, ResolvedScenario, RiskBand, ScenarioId,
    SourceRef, compute_scenario_rebrief_comparison, instantiate_night_wire_preset,
    night_wire_starters_for_room, resolve_prompt, resolve_scenario,
};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::messages::{
    CollapsedThreadSummaryRecord, ThreadParticipantMarkRecord, derive_participant_mark,
    format_convened_display, format_thread_summary_label,
};
use terminalq_store::search_pins::{
    ListPinsQuery, RoomPinRecord, SearchPinsError, SearchPinsStore, format_pin_summary_pill,
};
use terminalq_store::tx::{
    AtomicMutationStore, AuthorizedRoomSnapshot, CreateResourceMutation, MutationError, NewEvent,
    RoomResourceState, UpdateResourceMutation,
};

use crate::night_wire::{
    BriefingArtifact, DispatchSummary, DurableDissentItem, DurableNightWireState, EvidenceArtifact,
    FilingProgress, FilingStep, PrincipalAttribution, RoomDescriptor, RoomSnapshot,
    SnapshotArtifact, SnapshotContribution, SnapshotCounts, SnapshotWatermark, SubmissionResult,
    SubmissionStatus, VerdictArtifact,
};
use crate::night_wire_mandate::{
    BookArtifact, FinanceRebriefGenerator, FixedMandateClock, GeneratedRebriefBundle,
    LedgerArtifact, MANDATE_UPDATE_OPERATION, MandateArtifact, MandateClock, MandateConflictCode,
    MandateError, MandateUpdateCommand, MandateUpdateResult, MandateUpdateWithComparison,
    NightWireMandateCoordinator, ProvenanceLedgerEntry, RebriefContext, RebriefContribution,
    RebriefGenerator, RebriefStatus, RebriefVerdictArtifact,
};
use crate::submission::SubmissionError;

/// Durable idempotency operation identifier shared with Night Wire submissions
/// so SQLite's `BEGIN IMMEDIATE` writer transaction atomically prevents concurrent
/// cross-path idempotency key dual commits.
pub const DESK_SUBMIT_OPERATION: &str = "night_wire.submit";

const MAX_UNGUARDED_CAS_RETRIES: usize = 8;
const PROBE_RESOURCE_ID: &str = "sub_nw_desk_preflight";
const PROBE_EVENT_ID: &str = "evt_nw_desk_preflight.0001";
const MANDATE_PROBE_RESOURCE_ID: &str = "mandate_nw_desk_preflight";
const MANDATE_PROBE_EVENT_ID: &str = "evt_nw_mandate_preflight.0001";
const SYNTHESIS_LATENCY_MS: u64 = 900;
const SYNTHESIS_LATENCY_DISPLAY: &str = "0.9s";

static AUTO_MANDATE_NONCE: AtomicU64 = AtomicU64::new(1);

/// Command input for [`NightWireDeskRuntime::submit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskSubmissionCommand {
    pub room_id: String,
    pub actor_principal_id: String,
    pub prompt: String,
    pub idempotency_key: String,
    pub expected_revision: Option<u64>,
    pub starter_id: Option<String>,
    pub addressed_principal_ids: Vec<String>,
}

/// Durable record of a committed Night Wire desk submission, including its
/// separated execution addressing and resolved scenario identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskSubmissionRecord {
    pub submission_id: String,
    pub scenario_id: Option<ScenarioId>,
    pub addressed_principal_ids: Vec<String>,
    pub briefing_version: Option<u64>,
    pub result: SubmissionResult,
}

/// Extracts unique Night Wire specialist `principal_id` values from explicit `@agent`
/// mentions inside a prompt string (independent of client display filtering).
pub fn extract_mentioned_principal_ids(prompt: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for token in prompt.split_whitespace() {
        let Some(rest) = token.strip_prefix('@') else {
            continue;
        };
        let cleaned = rest.trim_end_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_');
        if cleaned.is_empty() {
            continue;
        }
        if let Some(agent) = NightWireAgent::from_mention(cleaned) {
            let pid = agent.principal_id().to_string();
            if seen.insert(pid.clone()) {
                out.push(pid);
            }
        }
    }
    out
}

/// Scenario-aware deterministic [`RebriefGenerator`] backed by `terminalq-finance`'s
/// full 3×3 Night Wire scenario matrix (`str_aapl_earnings`, `str_portfolio_drift`,
/// `str_nvda_print` × `Conservative`, `Balanced`, `Active`).
///
/// Reuses [`FinanceRebriefGenerator`] for `MandateArtifact` and `BookArtifact`
/// construction so financial formatting and cap-policy rules stay single-sourced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScenarioMatrixRebriefGenerator {
    scenario_id: ScenarioId,
}

impl ScenarioMatrixRebriefGenerator {
    /// Creates a re-brief generator pinned to `scenario_id`.
    pub const fn new(scenario_id: ScenarioId) -> Self {
        Self { scenario_id }
    }

    /// Returns the scenario resolved by this generator.
    pub const fn scenario_id(self) -> ScenarioId {
        self.scenario_id
    }
}

impl Default for ScenarioMatrixRebriefGenerator {
    fn default() -> Self {
        Self::new(ScenarioId::AaplEarnings)
    }
}

impl RebriefGenerator for ScenarioMatrixRebriefGenerator {
    fn generate(&self, ctx: &RebriefContext) -> Result<GeneratedRebriefBundle, MandateError> {
        let resolved = resolve_scenario(self.scenario_id, ctx.mandate)
            .map_err(|error| MandateError::CorruptState(error.to_string()))?;

        // Reuse night_wire_mandate's authoritative MandateArtifact & BookArtifact builder.
        let base_bundle = FinanceRebriefGenerator.generate(ctx)?;
        let mandate = base_bundle.mandate;
        let book = base_bundle.book;

        let brief_id = format!("brief_nw_{}", ctx.id_suffix);
        let verdict_id = format!("verdict_nw_{}", ctx.id_suffix);
        let ledger_id = format!("ledger_nw_{}", ctx.id_suffix);

        let evidence =
            build_evidence_artifacts(&ctx.room_id, &resolved, &ctx.occurred_at, &ctx.id_suffix);
        let ledger = build_ledger_artifact_from_resolved(
            &ledger_id,
            &ctx.room_id,
            &resolved,
            &ctx.occurred_at,
            &ctx.id_suffix,
        );

        let base_order = ctx.next_contribution_order.max(1);
        let mut contributions = Vec::with_capacity(resolved.dispatches.len() + 1);
        let mut dispatch_ids = Vec::with_capacity(resolved.dispatches.len());
        let mut specialist_ids_before_atlas = Vec::with_capacity(resolved.dispatches.len());

        for (index, dispatch) in resolved.dispatches.iter().enumerate() {
            let order = base_order
                .checked_add(u64::try_from(index).unwrap_or(0))
                .ok_or_else(|| {
                    MandateError::CorruptState("contribution order counter overflow".to_string())
                })?;
            let contribution_id = format!(
                "ctb_{}_{}",
                dispatch.agent.callsign().to_ascii_lowercase(),
                ctx.id_suffix
            );
            let linked = if dispatch.agent == NightWireAgent::Atlas {
                specialist_ids_before_atlas.clone()
            } else {
                specialist_ids_before_atlas.push(contribution_id.clone());
                Vec::new()
            };
            dispatch_ids.push(contribution_id.clone());
            contributions.push(build_dispatch_contribution(
                &contribution_id,
                &ctx.room_id,
                order,
                dispatch,
                &ctx.occurred_at,
                &ctx.id_suffix,
                linked,
            ));
        }

        let synthesis_order = base_order
            .checked_add(u64::try_from(resolved.dispatches.len()).unwrap_or(0))
            .ok_or_else(|| {
                MandateError::CorruptState("contribution order counter overflow".to_string())
            })?;
        let synthesis_id = format!("ctb_synthesis_{}", ctx.id_suffix);
        contributions.push(build_synthesis_contribution(
            &synthesis_id,
            &ctx.room_id,
            synthesis_order,
            &resolved,
            &ctx.occurred_at,
            &ctx.id_suffix,
            dispatch_ids,
        ));

        let contribution_ids: Vec<String> = contributions
            .iter()
            .map(|item| item.contribution_id.clone())
            .collect();
        let lede_evidence_ids: Vec<String> = resolved
            .lede
            .sources
            .iter()
            .map(|src| suffixed_id(&src.evidence_id, &ctx.id_suffix))
            .collect();

        let briefing = BriefingArtifact {
            artifact_id: brief_id,
            room_id: ctx.room_id.clone(),
            kind: "briefing".to_string(),
            revision: 1,
            created_at: ctx.occurred_at.clone(),
            title: resolved.lede.headline.clone(),
            lede: resolved.lede.body.clone(),
            version: ctx.briefing_version,
            status: "current".to_string(),
            supersedes: ctx.prior_briefing_id.clone(),
            contribution_ids,
            evidence_ids: lede_evidence_ids,
        };

        let verdict = build_verdict_artifact_from_resolved(
            &verdict_id,
            &ctx.room_id,
            &resolved,
            &ctx.occurred_at,
            &ctx.id_suffix,
            true,
        );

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

/// Deterministic offline 5-agent synthetic Night Wire desk runtime backed by SQLite.
#[derive(Debug, Clone)]
pub struct NightWireDeskRuntime {
    store: AtomicMutationStore,
    clock: Arc<dyn MandateClock>,
}

impl NightWireDeskRuntime {
    /// Creates a desk runtime backed by `store` and [`FixedMandateClock::default`].
    pub fn new(store: AtomicMutationStore) -> Self {
        Self {
            store,
            clock: Arc::new(FixedMandateClock::default()),
        }
    }

    /// Overrides the deterministic UTC timestamp clock.
    pub fn with_clock(mut self, clock: Arc<dyn MandateClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Returns a [`NightWireMandateCoordinator`] explicitly pinned to `scenario_id`
    /// and sharing this runtime's store and clock.
    pub fn mandate_coordinator_for_scenario(
        &self,
        scenario_id: ScenarioId,
    ) -> NightWireMandateCoordinator {
        NightWireMandateCoordinator::new(self.store.clone())
            .with_generator(Arc::new(ScenarioMatrixRebriefGenerator::new(scenario_id)))
            .with_clock(Arc::clone(&self.clock))
    }

    /// Opens a synthetic Night Wire room, deterministically seeding the initial
    /// balanced `str_aapl_earnings` 5-agent desk state if the room has no persisted
    /// Night Wire briefing yet, then returns the authoritative enriched [`RoomSnapshot`].
    pub async fn open_room(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<RoomSnapshot, SubmissionError> {
        let parsed_room = parse_contract_room_id(room_id)?;
        let parsed_actor = parse_contract_principal_id(actor_principal_id)?;

        let stored = self
            .store
            .authorized_room_snapshot(&parsed_room, &parsed_actor)
            .await
            .map_err(map_mutation_error)?;
        let parsed = parse_desk_resources(stored.resources())?;
        if parsed.has_current_desk_briefing() {
            let pins = load_visible_room_pins_for_snapshot(
                &self.store,
                &parsed_room,
                &parsed_actor,
                &self.clock.now_utc(),
            )
            .await?;
            return build_enriched_desk_snapshot(&stored, pins);
        }

        let open_key = deterministic_open_idempotency_key(&parsed_room)?;
        let seed_command = DeskSubmissionCommand {
            room_id: room_id.to_string(),
            actor_principal_id: actor_principal_id.to_string(),
            prompt: ScenarioId::AaplEarnings.prompt().to_string(),
            idempotency_key: open_key,
            expected_revision: Some(stored.metadata().revision().get()),
            starter_id: Some(ScenarioId::AaplEarnings.as_str().to_string()),
            addressed_principal_ids: Vec::new(),
        };

        match self.submit(seed_command).await {
            Ok(_) => self.room_snapshot(room_id, actor_principal_id).await,
            Err(SubmissionError::StaleRevision { .. }) => {
                // Another concurrent reader initialized the room first; verify a briefing
                // is now present and return the authoritative snapshot.
                let refreshed = self
                    .store
                    .authorized_room_snapshot(&parsed_room, &parsed_actor)
                    .await
                    .map_err(map_mutation_error)?;
                let refreshed_parsed = parse_desk_resources(refreshed.resources())?;
                if refreshed_parsed.has_current_desk_briefing() {
                    let pins = load_visible_room_pins_for_snapshot(
                        &self.store,
                        &parsed_room,
                        &parsed_actor,
                        &self.clock.now_utc(),
                    )
                    .await?;
                    build_enriched_desk_snapshot(&refreshed, pins)
                } else {
                    Err(SubmissionError::StaleRevision {
                        expected: stored.metadata().revision().get(),
                        actual: refreshed.metadata().revision().get(),
                    })
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Submits a starter chip or free-form prompt to the 5-agent synthetic Night Wire desk.
    ///
    /// - Validates `room_id`, `actor_principal_id`, `prompt`, `idempotency_key`,
    ///   optional `starter_id`, and optional unique `addressed_principal_ids`.
    /// - Enforces principal-scoped idempotency replay and conflict detection before
    ///   revision checks or scenario branching (including on raced guarded retries).
    /// - Enforces `expected_revision` CAS (including wide revisions above `i64::MAX`).
    /// - Respects and durably records `addressed_principal_ids` independently of any
    ///   client display filter.
    /// - Returns an honest `status: "unsupported"` [`SubmissionResult`] with
    ///   `lede: None`, `dispatches: []`, `artifact_ids: []` for unmatched prompts.
    pub async fn submit(
        &self,
        command: DeskSubmissionCommand,
    ) -> Result<SubmissionResult, SubmissionError> {
        let validated = validate_desk_command(&command)?;
        let fingerprint = desk_request_fingerprint(&command, &validated)?;
        let occurred_at = self.validated_now()?;

        // Precedence 1: principal-scoped idempotency replay / conflict check.
        if let Some(replayed) = self
            .preflight_replay(
                &validated.room_id,
                &validated.actor_principal_id,
                &validated.idempotency_key,
                &fingerprint,
                &occurred_at,
            )
            .await?
        {
            return Ok(replayed);
        }

        let max_attempts = if validated.expected_revision.is_some()
            || validated.unmatchable_expected_revision.is_some()
        {
            1
        } else {
            MAX_UNGUARDED_CAS_RETRIES
        };

        for attempt in 0..max_attempts {
            let stored = self
                .store
                .authorized_room_snapshot(&validated.room_id, &validated.actor_principal_id)
                .await
                .map_err(map_mutation_error)?;
            let current_room_revision = stored.metadata().revision().get();

            // Precedence 2: optimistic concurrency check (rechecking idempotency first
            // so a concurrent identical retry replays instead of returning StaleRevision).
            if let Some(unmatchable) = validated.unmatchable_expected_revision {
                if let Some(replayed) = self
                    .preflight_replay(
                        &validated.room_id,
                        &validated.actor_principal_id,
                        &validated.idempotency_key,
                        &fingerprint,
                        &occurred_at,
                    )
                    .await?
                {
                    return Ok(replayed);
                }
                return Err(SubmissionError::StaleRevision {
                    expected: unmatchable,
                    actual: current_room_revision,
                });
            }
            if let Some(expected) = validated.expected_revision {
                if expected.get() != current_room_revision {
                    if let Some(replayed) = self
                        .preflight_replay(
                            &validated.room_id,
                            &validated.actor_principal_id,
                            &validated.idempotency_key,
                            &fingerprint,
                            &occurred_at,
                        )
                        .await?
                    {
                        return Ok(replayed);
                    }
                    return Err(SubmissionError::StaleRevision {
                        expected: expected.get(),
                        actual: current_room_revision,
                    });
                }
            }

            let parsed = parse_desk_resources(stored.resources())?;
            let active_mandate = parsed.active_mandate_config()?;
            let suffix = deterministic_desk_suffix(
                &validated.room_id,
                &validated.actor_principal_id,
                validated.idempotency_key.as_str(),
            );
            let submission_id = format!("sub_nw_{suffix}");

            let cas_revision = Revision::new(current_room_revision).map_err(|_| {
                SubmissionError::Script("room revision exceeds SQLite range".to_string())
            })?;

            let resolution = resolve_prompt(
                validated.starter_id.map(ScenarioId::as_str),
                &validated.prompt,
                active_mandate,
            )
            .map_err(|error| SubmissionError::Script(error.to_string()))?;

            match resolution {
                terminalq_finance::PromptResolution::Filed(resolved) => {
                    let actor_author =
                        resolve_actor_attribution(&stored, validated.actor_principal_id.as_str());
                    let (lead_create, updates, trailing_creates) = build_filed_desk_batch(
                        &validated,
                        &fingerprint,
                        cas_revision,
                        &suffix,
                        &submission_id,
                        &occurred_at,
                        actor_author,
                        &resolved,
                        &parsed,
                    )?;

                    match self
                        .store
                        .commit_creates_and_updates_atomically(
                            lead_create,
                            updates,
                            trailing_creates,
                        )
                        .await
                    {
                        Ok((final_revision, _replayed)) => {
                            let result = self
                                .load_committed_submission_result(&submission_id)
                                .await?;
                            if result.revision != final_revision.get() {
                                return Err(SubmissionError::Script(
                                    "persisted desk submission revision does not match transaction receipt"
                                        .to_string(),
                                ));
                            }
                            return Ok(result);
                        }
                        Err(MutationError::StaleRevision { expected, actual }) => {
                            if let Some(replayed) = self
                                .preflight_replay(
                                    &validated.room_id,
                                    &validated.actor_principal_id,
                                    &validated.idempotency_key,
                                    &fingerprint,
                                    &occurred_at,
                                )
                                .await?
                            {
                                return Ok(replayed);
                            }
                            if validated.expected_revision.is_none() && attempt + 1 < max_attempts {
                                continue;
                            }
                            return Err(SubmissionError::StaleRevision {
                                expected: expected.get(),
                                actual: actual.get(),
                            });
                        }
                        Err(error) => return Err(map_mutation_error(error)),
                    }
                }
                terminalq_finance::PromptResolution::Unsupported(fallback) => {
                    let create = build_unsupported_desk_create(
                        &validated,
                        &fingerprint,
                        cas_revision,
                        &suffix,
                        &submission_id,
                        &occurred_at,
                        &fallback.scope_explanation,
                    )?;
                    match self.store.create_resource(create).await {
                        Ok(outcome) => {
                            let final_revision = outcome.receipt().room_revision();
                            let result = self
                                .load_committed_submission_result(&submission_id)
                                .await?;
                            if result.revision != final_revision.get() {
                                return Err(SubmissionError::Script(
                                    "persisted unsupported submission revision does not match transaction receipt"
                                        .to_string(),
                                ));
                            }
                            return Ok(result);
                        }
                        Err(MutationError::StaleRevision { expected, actual }) => {
                            if let Some(replayed) = self
                                .preflight_replay(
                                    &validated.room_id,
                                    &validated.actor_principal_id,
                                    &validated.idempotency_key,
                                    &fingerprint,
                                    &occurred_at,
                                )
                                .await?
                            {
                                return Ok(replayed);
                            }
                            if validated.expected_revision.is_none() && attempt + 1 < max_attempts {
                                continue;
                            }
                            return Err(SubmissionError::StaleRevision {
                                expected: expected.get(),
                                actual: actual.get(),
                            });
                        }
                        Err(error) => return Err(map_mutation_error(error)),
                    }
                }
            }
        }

        Err(SubmissionError::Script(
            "concurrent Night Wire desk submissions exceeded retry budget".to_string(),
        ))
    }

    /// Atomically updates the room's mandate and re-briefs the room's active scenario
    /// resolved from the **exact same resource snapshot** guarded by SQLite CAS.
    ///
    /// - Recomputes the active scenario on every CAS retry so a concurrent scenario
    ///   submission can never cause a stale-scenario mandate re-brief to commit.
    /// - Propagates all store, authorization, and decoding failures rather than
    ///   silently falling back to AAPL.
    /// - Preserves exact principal-scoped idempotency replay and conflict semantics
    ///   interoperable with [`NightWireMandateCoordinator`].
    pub async fn update_mandate(
        &self,
        command: MandateUpdateCommand,
    ) -> Result<MandateUpdateResult, MandateError> {
        self.update_mandate_with_comparison(command)
            .await
            .map(|response| response.result)
    }

    /// Processes a scenario-aware Night Wire mandate update and returns both the
    /// authoritative [`MandateUpdateResult`] and any server-computed `v(N-1) -> vN`
    /// [`RebriefComparisonSummary`] (`D-C1`).
    pub async fn update_mandate_with_comparison(
        &self,
        command: MandateUpdateCommand,
    ) -> Result<MandateUpdateWithComparison, MandateError> {
        let Some(validated) = parse_valid_mandate_command(&command) else {
            // Delegate invalid commands to NightWireMandateCoordinator so field-level
            // ValidationProblem diagnostics stay 100% single-sourced without touching SQLite.
            let result = NightWireMandateCoordinator::new(self.store.clone())
                .with_clock(Arc::clone(&self.clock))
                .update_mandate(command)
                .await?;
            return Ok(MandateUpdateWithComparison {
                result,
                comparison: None,
            });
        };

        let fingerprint = mandate_update_request_fingerprint(&validated)?;
        let occurred_at = self.validated_now_mandate()?;

        // Precedence 1: principal-scoped idempotency replay or conflict check.
        if let Some(ref key) = validated.idempotency_key {
            if let Some(replayed) = self
                .preflight_mandate_replay(
                    &validated.room_id,
                    &validated.actor_principal_id,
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
            // Single consistent snapshot read provides room revision, active mandate,
            // AND active scenario; any store or decode error fails closed immediately.
            let stored = self
                .store
                .authorized_room_snapshot(&validated.room_id, &validated.actor_principal_id)
                .await
                .map_err(map_mandate_mutation_error)?;
            let current_room_revision = stored.metadata().revision().get();

            // Precedence 2: optimistic concurrency guard (`expected_revision`),
            // rechecking idempotency replay first to close the concurrent-retry window.
            if let Some(expected) = validated.expected_revision {
                if expected != current_room_revision {
                    if let Some(ref key) = validated.idempotency_key {
                        if let Some(replayed) = self
                            .preflight_mandate_replay(
                                &validated.room_id,
                                &validated.actor_principal_id,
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

            let parsed = parse_desk_resources(stored.resources())
                .map_err(|error| MandateError::CorruptState(error.to_string()))?;
            let active_mandate_entry = parsed.current_mandate();
            let active_config = parsed
                .active_mandate_config()
                .map_err(|error| MandateError::CorruptState(error.to_string()))?;
            let active_scenario = parsed.active_scenario();

            let target_config = MandateConfig {
                risk_band: validated.risk_band.unwrap_or(active_config.risk_band),
                horizon: validated.horizon.unwrap_or(active_config.horizon),
                coverage: validated.coverage.unwrap_or(active_config.coverage),
            };

            // Precedence 3: no-op short-circuit (zero new versions, zero writes, zero events).
            if target_config == active_config {
                let mandate = match active_mandate_entry {
                    Some(entry) => entry.mandate.clone(),
                    None => synthesize_default_mandate_via_finance(
                        validated.room_id.as_str(),
                        active_config,
                        &occurred_at,
                    )?,
                };
                return Ok(MandateUpdateWithComparison {
                    result: MandateUpdateResult {
                        mandate,
                        room_revision: current_room_revision,
                        changed: false,
                        rebrief_status: RebriefStatus::Unchanged,
                        superseded_artifact_id: None,
                        briefing_artifact_id: None,
                    },
                    comparison: None,
                });
            }

            let next_mandate_version = parsed.next_mandate_version_mandate()?;
            let next_briefing_version = parsed.next_briefing_version_mandate()?;
            let next_contribution_order = parsed.next_contribution_order_mandate()?;
            let (effective_key, id_suffix) = match validated.idempotency_key.clone() {
                Some(key) => {
                    let suffix = deterministic_mandate_suffix(
                        &validated.room_id,
                        &validated.actor_principal_id,
                        key.as_str(),
                    );
                    (key, suffix)
                }
                None => {
                    let key = synthesize_auto_mandate_key(
                        &validated.room_id,
                        &validated.actor_principal_id,
                        current_room_revision,
                        next_mandate_version,
                        &fingerprint,
                        &occurred_at,
                    )?;
                    let suffix = deterministic_unkeyed_mandate_suffix(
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

            let prior_briefing = parsed.current_briefing().cloned();
            let ctx = RebriefContext {
                room_id: validated.room_id.as_str().to_string(),
                mandate: target_config,
                mandate_version: next_mandate_version,
                briefing_version: next_briefing_version,
                prior_mandate_id: active_mandate_entry
                    .map(|entry| entry.mandate.artifact_id.clone()),
                prior_briefing_id: prior_briefing
                    .as_ref()
                    .map(|brief| brief.artifact_id.clone()),
                next_contribution_order,
                occurred_at: occurred_at.clone(),
                id_suffix,
            };

            let bundle = ScenarioMatrixRebriefGenerator::new(active_scenario).generate(&ctx)?;
            let comparison = match prior_briefing.as_ref() {
                Some(prev_brief)
                    if prev_brief.version >= 1
                        && bundle.briefing.version >= 2
                        && bundle.briefing.version > prev_brief.version =>
                {
                    let prev_resolved = resolve_scenario(active_scenario, active_config)
                        .map_err(|error| MandateError::CorruptState(error.to_string()))?;
                    let curr_resolved = resolve_scenario(active_scenario, target_config)
                        .map_err(|error| MandateError::CorruptState(error.to_string()))?;
                    let meta = RebriefComparisonMetadata {
                        comparison_id: None,
                        room_id: &ctx.room_id,
                        previous_briefing_artifact_id: &prev_brief.artifact_id,
                        current_briefing_artifact_id: &bundle.briefing.artifact_id,
                        previous_version: prev_brief.version,
                        current_version: bundle.briefing.version,
                        mandate_artifact_id: &bundle.mandate.artifact_id,
                        created_at: &ctx.occurred_at,
                    };
                    Some(
                        compute_scenario_rebrief_comparison(&meta, &prev_resolved, &curr_resolved)
                            .map_err(|error| MandateError::CorruptState(error.to_string()))?,
                    )
                }
                _ => None,
            };
            let cas_revision = Revision::new(current_room_revision).map_err(|_| {
                MandateError::CorruptState("room revision exceeds SQLite range".to_string())
            })?;
            let (lead_create, updates, trailing_creates) = build_mandate_atomic_batch(
                &validated.room_id,
                &validated.actor_principal_id,
                &effective_key,
                &fingerprint,
                cas_revision,
                &ctx,
                &bundle,
                &parsed,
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
                            .load_committed_mandate_result_by_key(
                                &validated.room_id,
                                &validated.actor_principal_id,
                                &effective_key,
                                &fingerprint,
                                &occurred_at,
                            )
                            .await;
                    }
                    return Ok(MandateUpdateWithComparison {
                        result: MandateUpdateResult {
                            mandate: bundle.mandate,
                            room_revision: final_revision.get(),
                            changed: true,
                            rebrief_status: RebriefStatus::Completed,
                            superseded_artifact_id: ctx.prior_mandate_id,
                            briefing_artifact_id: Some(bundle.briefing.artifact_id),
                        },
                        comparison,
                    });
                }
                Err(MutationError::StaleRevision { expected, actual }) => {
                    if let Some(ref key) = validated.idempotency_key {
                        if let Some(replayed) = self
                            .preflight_mandate_replay(
                                &validated.room_id,
                                &validated.actor_principal_id,
                                key,
                                &fingerprint,
                                &occurred_at,
                            )
                            .await?
                        {
                            return Ok(replayed);
                        }
                    }
                    if validated.expected_revision.is_none() && attempt + 1 < max_attempts {
                        // A concurrent submission or mandate change committed between our
                        // snapshot read and BEGIN IMMEDIATE; loop to re-read both revision
                        // and active_scenario atomically.
                        continue;
                    }
                    return Err(MandateError::Conflict {
                        code: MandateConflictCode::StaleRevision,
                        detail: format!(
                            "stale room revision: expected {}, actual {}",
                            expected.get(),
                            actual.get()
                        ),
                    });
                }
                Err(error) => return Err(map_mandate_mutation_error(error)),
            }
        }

        Err(MandateError::Conflict {
            code: MandateConflictCode::StaleRevision,
            detail: "concurrent mandate updates exceeded retry budget".to_string(),
        })
    }

    /// Reconstructs the authoritative enriched Night Wire [`RoomSnapshot`] from one
    /// consistent SQLite read.
    pub async fn room_snapshot(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<RoomSnapshot, SubmissionError> {
        let parsed_room = parse_contract_room_id(room_id)?;
        let parsed_actor = parse_contract_principal_id(actor_principal_id)?;
        let stored = self
            .store
            .authorized_room_snapshot(&parsed_room, &parsed_actor)
            .await
            .map_err(map_mutation_error)?;
        let pins = load_visible_room_pins_for_snapshot(
            &self.store,
            &parsed_room,
            &parsed_actor,
            &self.clock.now_utc(),
        )
        .await?;
        build_enriched_desk_snapshot(&stored, pins)
    }

    /// Reads the room's active persisted [`MandateConfig`] (defaulting to
    /// [`MandateConfig::default`] when no Night Wire mandate has been committed yet).
    pub(crate) async fn active_mandate_config(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
    ) -> Result<MandateConfig, SubmissionError> {
        let stored = self
            .store
            .authorized_room_snapshot(room_id, actor_principal_id)
            .await
            .map_err(map_mutation_error)?;
        let parsed = parse_desk_resources(stored.resources())?;
        parsed.active_mandate_config()
    }

    /// Returns all durable Night Wire desk submission records in revision order.
    pub async fn submission_records(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<Vec<DeskSubmissionRecord>, SubmissionError> {
        let parsed_room = parse_contract_room_id(room_id)?;
        let parsed_actor = parse_contract_principal_id(actor_principal_id)?;
        let resources = self
            .store
            .authorized_room_resources(&parsed_room, &parsed_actor)
            .await
            .map_err(map_mutation_error)?;
        let parsed = parse_desk_resources(&resources)?;
        Ok(parsed
            .desk_submissions
            .into_iter()
            .map(|entry| DeskSubmissionRecord {
                submission_id: entry.result.submission_id.clone(),
                scenario_id: entry.scenario_id,
                addressed_principal_ids: entry.addressed_principal_ids,
                briefing_version: entry.briefing_version,
                result: entry.result,
            })
            .collect())
    }

    fn validated_now(&self) -> Result<String, SubmissionError> {
        let timestamp = self.clock.now_utc();
        validate_utc_timestamp(&timestamp)?;
        Ok(timestamp)
    }

    fn validated_now_mandate(&self) -> Result<String, MandateError> {
        self.validated_now()
            .map_err(|error| MandateError::CorruptState(error.to_string()))
    }

    async fn preflight_replay(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        idempotency_key: &IdempotencyKey,
        fingerprint: &RequestFingerprint,
        occurred_at: &str,
    ) -> Result<Option<SubmissionResult>, SubmissionError> {
        let probe = CreateResourceMutation {
            actor_principal_id: actor_principal_id.clone(),
            operation: DESK_SUBMIT_OPERATION.to_string(),
            idempotency_key: idempotency_key.clone(),
            request_fingerprint: fingerprint.clone(),
            room_id: room_id.clone(),
            resource_id: ResourceId::parse(PROBE_RESOURCE_ID)
                .map_err(|_| SubmissionError::InvalidRequest)?,
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: "{}".to_string(),
            occurred_at: occurred_at.to_string(),
            events: vec![
                NewEvent::new(
                    EventId::parse(PROBE_EVENT_ID).map_err(|_| SubmissionError::InvalidRequest)?,
                    "submission.filing",
                    json!({
                        "submission_id": PROBE_RESOURCE_ID,
                        "step_id": "step_nw_preflight",
                        "label": "Preflight probe",
                        "status": "complete",
                    })
                    .to_string(),
                    occurred_at,
                )
                .map_err(map_mutation_error)?,
            ],
        };
        let Some(outcome) = self
            .store
            .preflight_create_resource(&probe)
            .await
            .map_err(map_mutation_error)?
        else {
            return Ok(None);
        };
        let result = self
            .load_committed_submission_result(outcome.receipt().resource_id().as_str())
            .await?;
        Ok(Some(result))
    }

    async fn preflight_mandate_replay(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        idempotency_key: &IdempotencyKey,
        fingerprint: &RequestFingerprint,
        occurred_at: &str,
    ) -> Result<Option<MandateUpdateWithComparison>, MandateError> {
        let probe = CreateResourceMutation {
            actor_principal_id: actor_principal_id.clone(),
            operation: MANDATE_UPDATE_OPERATION.to_string(),
            idempotency_key: idempotency_key.clone(),
            request_fingerprint: fingerprint.clone(),
            room_id: room_id.clone(),
            resource_id: ResourceId::parse(MANDATE_PROBE_RESOURCE_ID).map_err(|_| {
                MandateError::CorruptState("invalid mandate preflight resource id".to_string())
            })?,
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: "{}".to_string(),
            occurred_at: occurred_at.to_string(),
            events: vec![
                NewEvent::new(
                    EventId::parse(MANDATE_PROBE_EVENT_ID).map_err(|_| {
                        MandateError::CorruptState("invalid mandate preflight event id".to_string())
                    })?,
                    "artifact.published",
                    json!({
                        "artifact_id": MANDATE_PROBE_RESOURCE_ID,
                        "artifact_kind": "mandate",
                        "revision": 1,
                        "version": 1,
                        "status": "current",
                    })
                    .to_string(),
                    occurred_at,
                )
                .map_err(map_mandate_mutation_error)?,
            ],
        };
        let Some(outcome) = self
            .store
            .preflight_create_resource(&probe)
            .await
            .map_err(map_mandate_mutation_error)?
        else {
            return Ok(None);
        };
        let result = self
            .load_committed_mandate_result(outcome.receipt().resource_id())
            .await?;
        Ok(Some(result))
    }

    async fn load_committed_mandate_result_by_key(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        idempotency_key: &IdempotencyKey,
        fingerprint: &RequestFingerprint,
        occurred_at: &str,
    ) -> Result<MandateUpdateWithComparison, MandateError> {
        self.preflight_mandate_replay(
            room_id,
            actor_principal_id,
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

    async fn load_committed_mandate_result(
        &self,
        resource_id: &ResourceId,
    ) -> Result<MandateUpdateWithComparison, MandateError> {
        let state = self
            .store
            .resource_state(resource_id)
            .await
            .map_err(map_mandate_mutation_error)?
            .ok_or_else(|| {
                MandateError::CorruptState(format!(
                    "committed mandate resource {} not found",
                    resource_id.as_str()
                ))
            })?;
        let durable: DurableDeskResource =
            serde_json::from_str(state.state_json()).map_err(|error| {
                MandateError::CorruptState(format!(
                    "invalid durable mandate resource {}: {error}",
                    resource_id.as_str()
                ))
            })?;
        match durable {
            DurableDeskResource::Mandate {
                committed_result,
                comparison,
                ..
            } => Ok(MandateUpdateWithComparison {
                result: *committed_result,
                comparison: comparison.map(|item| *item),
            }),
            _ => Err(MandateError::CorruptState(format!(
                "resource {} is not a Night Wire mandate record",
                resource_id.as_str()
            ))),
        }
    }

    async fn load_committed_submission_result(
        &self,
        submission_id: &str,
    ) -> Result<SubmissionResult, SubmissionError> {
        let resource_id =
            ResourceId::parse(submission_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let state = self
            .store
            .resource_state(&resource_id)
            .await
            .map_err(map_mutation_error)?
            .ok_or(SubmissionError::SnapshotNotFound)?;
        let durable: DurableDeskResource = serde_json::from_str(state.state_json())
            .map_err(|error| SubmissionError::Script(error.to_string()))?;
        match durable {
            DurableDeskResource::DeskSubmission { result, .. } => Ok(*result),
            _ => Err(SubmissionError::SnapshotNotFound),
        }
    }
}

const DESK_AND_MANDATE_KINDS: &[&str] = &[
    "night_wire_mandate",
    "night_wire_book",
    "night_wire_briefing",
    "night_wire_verdict",
    "night_wire_ledger",
    "night_wire_dispatch",
    "night_wire_desk_submission",
];

const LEGACY_STATE_KINDS: &[&str] = &[
    "submission_progress",
    "submission",
    "dispatch",
    "briefing",
    "verdict",
];

/// Returns `true` when the room's stored resources include any Night Wire 5-agent
/// desk or versioned mandate state.
pub(crate) fn has_night_wire_desk_or_mandate_resources(resources: &[RoomResourceState]) -> bool {
    resources.iter().any(|resource| {
        serde_json::from_str::<Value>(resource.state_json())
            .ok()
            .and_then(|value| {
                value
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(|kind| DESK_AND_MANDATE_KINDS.contains(&kind))
            })
            .unwrap_or(false)
    })
}

/// Loads visible room and personal pins for snapshot enrichment, returning an
/// empty list only for legacy schemas/rooms that lack pin metadata rows while
/// propagating real storage, authorization, expiry, and corruption failures.
pub(crate) async fn load_visible_room_pins_for_snapshot(
    store: &AtomicMutationStore,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    now: &str,
) -> Result<Vec<RoomPinRecord>, SubmissionError> {
    let pin_store = SearchPinsStore::new(store.pool().clone());
    pin_store
        .list_visible_pins_for_snapshot(ListPinsQuery {
            room_id: room_id.clone(),
            actor_principal_id: actor_principal_id.clone(),
            now: now.to_owned(),
        })
        .await
        .map_err(|error| match error {
            SearchPinsError::Forbidden => SubmissionError::ActorNotRoomMember,
            SearchPinsError::RoomNotFound => SubmissionError::RoomNotFound,
            SearchPinsError::RoomExpired => SubmissionError::Script("room has expired".to_string()),
            SearchPinsError::Validation(_) => SubmissionError::InvalidRequest,
            SearchPinsError::Storage(sqlx_err) => {
                SubmissionError::Persistence(MutationError::Storage(sqlx_err))
            }
            SearchPinsError::CorruptData(msg) => {
                SubmissionError::Persistence(MutationError::CorruptData(msg))
            }
            SearchPinsError::Conflict { code } => {
                SubmissionError::Script(format!("pin store conflict: {code:?}"))
            }
            SearchPinsError::NotFound => SubmissionError::SnapshotNotFound,
        })
}

/// Assembles the contract-exact enriched Night Wire [`RoomSnapshot`] from one
/// consistent [`AuthorizedRoomSnapshot`] read, preserving any earlier legacy
/// room history alongside Night Wire desk and mandate state.
pub(crate) fn build_enriched_desk_snapshot(
    stored: &AuthorizedRoomSnapshot,
    persisted_pins: Vec<RoomPinRecord>,
) -> Result<RoomSnapshot, SubmissionError> {
    let metadata = stored.metadata();
    let parsed = parse_desk_resources(stored.resources())?;

    let active_mandate_config = parsed.active_mandate_config()?;
    let active_scenario = parsed.active_scenario();
    let current_desk_briefing_version = parsed.current_desk_briefing().map(|b| b.version);

    // Select the latest filing across both desk submissions and legacy submissions/progress.
    let latest_filing = parsed
        .desk_submissions
        .iter()
        .map(|sub| {
            (
                sub.result.revision,
                sub.result.filing.clone(),
                sub.result.generated_at.clone(),
            )
        })
        .chain(parsed.legacy_filings.iter().cloned())
        .max_by_key(|(revision, _, _)| *revision);

    // Compute the chronologically latest committed mutation timestamp across all
    // room artifacts, filings, contributions, and room creation.
    let latest_timestamp = compute_latest_snapshot_timestamp(
        metadata.created_at(),
        latest_filing.as_ref().map(|(_, _, ts)| ts.as_str()),
        &parsed,
    );

    // Materialize the 5-agent Night Wire room profile preset with live activity fields.
    let mut preset =
        instantiate_night_wire_preset(metadata.room_id().as_str(), metadata.created_at())
            .map_err(|error| SubmissionError::Script(error.to_string()))?;

    let live_activities = resolve_live_participant_activities(
        &parsed,
        active_scenario,
        active_mandate_config,
        current_desk_briefing_version,
    )?;
    if let Some(activities) = live_activities {
        for update in activities {
            if let Some(bot) = preset.participant_mut(update.agent) {
                bot.set_activity(update.activity, update.activity_status)
                    .map_err(|error| SubmissionError::Script(error.to_string()))?;
            }
        }
    }

    let preset_by_id: BTreeMap<&str, &terminalq_finance::RoomPresetParticipant> = preset
        .participants
        .iter()
        .map(|bot| (bot.principal_id.as_str(), bot))
        .collect();

    // Build participants from stored room membership, merging enriched Night Wire bot
    // fields into any matching stored bot member while preserving stored membership metadata.
    let mut participants = Vec::new();
    let mut seen_principals = BTreeSet::new();
    for participant in stored.participants() {
        let pid = participant.principal_id().as_str();
        if !seen_principals.insert(pid.to_string()) {
            continue;
        }
        if let Some(bot) = preset_by_id.get(pid) {
            participants.push(json!({
                "principal_id": pid,
                "kind": bot.kind,
                "display_name": bot.display_name,
                "handle": bot.handle,
                "role": bot.role,
                "specialty": bot.specialty,
                "status": "active",
                "joined_at": participant.joined_at(),
                "callsign": bot.callsign,
                "mark": bot.mark,
                "activity": bot.activity,
                "activity_status": activity_status_str(bot.activity_status),
            }));
        } else {
            let mut value = json!({
                "principal_id": pid,
                "kind": participant.kind(),
                "display_name": participant.display_name(),
                "role": participant.role(),
                "specialty": null,
                "status": "active",
                "joined_at": participant.joined_at(),
            });
            if pid == "prn_owner_human" {
                value["handle"] = json!("@owner");
            }
            participants.push(value);
        }
    }

    // Append any Night Wire preset bots not already stored in room_members.
    for bot in &preset.participants {
        if seen_principals.insert(bot.principal_id.clone()) {
            participants.push(json!({
                "principal_id": bot.principal_id,
                "kind": bot.kind,
                "display_name": bot.display_name,
                "handle": bot.handle,
                "role": bot.role,
                "specialty": bot.specialty,
                "status": bot.status,
                "joined_at": bot.joined_at,
                "callsign": bot.callsign,
                "mark": bot.mark,
                "activity": bot.activity,
                "activity_status": activity_status_str(bot.activity_status),
            }));
        }
    }

    // Merge legacy + desk contributions in strict ascending order.
    let mut contributions: Vec<SnapshotContribution> = parsed.legacy_contributions;
    contributions.extend(
        parsed
            .contributions
            .into_iter()
            .map(SnapshotContribution::from),
    );
    contributions.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.contribution_id.cmp(&b.contribution_id))
    });

    // Preserve any legacy contribution or verdict dissent contributors as participants.
    for contribution in &contributions {
        if seen_principals.insert(contribution.author.principal_id.clone()) {
            let mut participant = json!({
                "principal_id": contribution.author.principal_id,
                "kind": contribution.author.kind,
                "display_name": contribution.author.display_name,
                "role": if contribution.author.kind == "bot" { "bot" } else { "member" },
                "specialty": null,
                "status": "active",
                "joined_at": contribution.created_at,
            });
            if let Some(handle) = contribution.author.handle.as_ref() {
                participant["handle"] = json!(handle);
            }
            participants.push(participant);
        }
    }
    for (verdict, _) in &parsed.legacy_verdicts {
        for dissent in &verdict.dissent {
            let contributor = &dissent.contributor;
            if seen_principals.insert(contributor.principal_id.clone()) {
                let mut participant = json!({
                    "principal_id": contributor.principal_id,
                    "kind": contributor.kind,
                    "display_name": contributor.display_name,
                    "role": if contributor.kind == "bot" { "bot" } else { "member" },
                    "specialty": null,
                    "status": "active",
                    "joined_at": verdict.created_at,
                });
                if let Some(handle) = contributor.handle.as_ref() {
                    participant["handle"] = json!(handle);
                }
                participants.push(participant);
            }
        }
    }

    // Deduplicate evidence deterministically across legacy + desk briefings.
    let mut seen_evidence_ids = BTreeSet::new();
    let mut evidence = Vec::new();
    for (_, _, items) in &parsed.legacy_briefings {
        for item in items {
            if seen_evidence_ids.insert(item.evidence_id.clone()) {
                evidence.push(item.clone());
            }
        }
    }
    for (_, _, items) in &parsed.briefings {
        for item in items {
            if seen_evidence_ids.insert(item.evidence_id.clone()) {
                evidence.push(item.clone());
            }
        }
    }

    let mut rebrief_comparisons: Vec<RebriefComparisonSummary> = parsed
        .mandates
        .iter()
        .filter_map(|entry| entry.comparison.clone())
        .collect();
    rebrief_comparisons.sort_by(|a, b| {
        a.previous_version
            .cmp(&b.previous_version)
            .then_with(|| a.current_version.cmp(&b.current_version))
            .then_with(|| a.comparison_id.cmp(&b.comparison_id))
    });

    // Build server-computed CollapsedThreadSummary entries for each Night Wire
    // briefing bundle (parallel wall_time_ms = max specialist latency, never sum).
    let contrib_by_id: BTreeMap<&str, &SnapshotContribution> = contributions
        .iter()
        .map(|c| (c.contribution_id.as_str(), c))
        .collect();
    let mut collapsed_dispatch_ids: BTreeSet<String> = BTreeSet::new();
    let mut synthesis_briefing_links: BTreeMap<String, String> = BTreeMap::new();
    let mut thread_summaries: Vec<CollapsedThreadSummaryRecord> = Vec::new();

    for (briefing, _, _) in &parsed.briefings {
        let mut dispatch_ids = Vec::new();
        let mut synthesis_id: Option<String> = None;
        let mut trigger_id: Option<String> = None;
        let mut marks: Vec<ThreadParticipantMarkRecord> = Vec::new();
        let mut mark_index_by_principal: BTreeMap<String, usize> = BTreeMap::new();
        let mut max_parallel_latency_ms: u64 = 0;

        for cid in &briefing.contribution_ids {
            let Some(item) = contrib_by_id.get(cid.as_str()) else {
                continue;
            };
            match item.kind.as_str() {
                "message" => {
                    if trigger_id.is_none() {
                        trigger_id = Some(item.contribution_id.clone());
                    }
                }
                "synthesis" => {
                    synthesis_id = Some(item.contribution_id.clone());
                    synthesis_briefing_links
                        .insert(item.contribution_id.clone(), briefing.artifact_id.clone());
                }
                "dispatch" => {
                    dispatch_ids.push(item.contribution_id.clone());
                    collapsed_dispatch_ids.insert(item.contribution_id.clone());
                    if let Some(ms) = item.latency_ms {
                        max_parallel_latency_ms = max_parallel_latency_ms.max(ms);
                    }
                    let is_dissent =
                        item.dissent == Some(true) || item.stance.as_deref() == Some("challenges");
                    if let Some(&idx) = mark_index_by_principal.get(&item.author.principal_id) {
                        if is_dissent {
                            marks[idx].dissent = true;
                        }
                    } else {
                        let mark = if let Some(bot) =
                            preset_by_id.get(item.author.principal_id.as_str())
                        {
                            ThreadParticipantMarkRecord {
                                principal_id: item.author.principal_id.clone(),
                                callsign: bot.callsign.clone(),
                                mark: bot.mark.clone(),
                                dissent: is_dissent,
                            }
                        } else {
                            derive_participant_mark(
                                &item.author.principal_id,
                                &item.author.display_name,
                                is_dissent,
                            )
                        };
                        mark_index_by_principal
                            .insert(item.author.principal_id.clone(), marks.len());
                        marks.push(mark);
                    }
                }
                _ => {}
            }
        }

        if dispatch_ids.is_empty() {
            continue;
        }
        let resolved_trigger = trigger_id
            .or_else(|| dispatch_ids.first().cloned())
            .unwrap_or_else(|| briefing.artifact_id.clone());
        let reply_count = u32::try_from(dispatch_ids.len()).unwrap_or(u32::MAX);
        let dissent_count =
            u32::try_from(marks.iter().filter(|m| m.dissent).count()).unwrap_or(u32::MAX);
        let turn_suffix = briefing
            .artifact_id
            .strip_prefix("brief_")
            .unwrap_or(&briefing.artifact_id);
        let turn_id = format!("trn_{turn_suffix}");
        thread_summaries.push(CollapsedThreadSummaryRecord {
            turn_id,
            trigger_contribution_id: resolved_trigger,
            synthesis_contribution_id: synthesis_id,
            briefing_artifact_id: Some(briefing.artifact_id.clone()),
            participant_marks: marks,
            reply_count,
            handoff_count: 0,
            dissent_count,
            wall_time_ms: Some(max_parallel_latency_ms),
            convened_display: Some(format_convened_display(max_parallel_latency_ms)),
            summary_label: format_thread_summary_label(reply_count, 0),
            status: "complete".to_owned(),
            default_collapsed: true,
            dispatch_contribution_ids: dispatch_ids,
        });
    }

    // Build snapshot pins: preserve persisted room/personal pins, or surface a
    // default server-authored summary_pill for the active Night Wire briefing.
    let mut pins = persisted_pins;
    if pins.is_empty() {
        if let Some(current_briefing) = parsed
            .briefings
            .iter()
            .rev()
            .find(|(b, _, _)| b.status == "current")
            .map(|(b, _, _)| b)
        {
            let current_verdict = parsed
                .verdicts
                .iter()
                .rev()
                .find(|(v, _, _, _)| v.status == "current")
                .map(|(v, _, _, _)| v);
            let pill_body = current_verdict
                .and_then(|v| v.stance_label.as_deref())
                .map(|stance| format!("{stance} (v{})", current_briefing.version))
                .unwrap_or_else(|| {
                    format!("{} (v{})", current_briefing.title, current_briefing.version)
                });
            let pin_suffix = current_briefing
                .artifact_id
                .strip_prefix("brief_")
                .unwrap_or(&current_briefing.artifact_id);
            pins.push(RoomPinRecord {
                pin_id: format!("pin_{pin_suffix}"),
                room_id: metadata.room_id().to_string(),
                scope: "room".to_owned(),
                target_kind: "artifact".to_owned(),
                target_id: current_briefing.artifact_id.clone(),
                target_seq: u64::try_from(metadata.last_event_sequence().max(1)).unwrap_or(1),
                revision: 1,
                label: Some(current_briefing.title.clone()),
                created_by_principal_id: metadata.owner_principal_id().to_string(),
                created_at: current_briefing.created_at.clone(),
                summary_pill: Some(format_pin_summary_pill(
                    Some(&pill_body),
                    "artifact",
                    &current_briefing.artifact_id,
                )),
            });
        }
    }

    let mut artifacts = Vec::with_capacity(
        parsed.legacy_briefings.len()
            + parsed.legacy_verdicts.len()
            + parsed.briefings.len()
            + parsed.mandates.len()
            + parsed.books.len()
            + parsed.ledgers.len()
            + parsed.verdicts.len(),
    );
    for (briefing, _, _) in parsed.legacy_briefings {
        artifacts.push(SnapshotArtifact::Briefing(briefing));
    }
    for (briefing, _, _) in parsed.briefings {
        artifacts.push(SnapshotArtifact::Briefing(briefing));
    }
    for record in parsed.mandates {
        artifacts.push(SnapshotArtifact::Mandate(record.mandate));
    }
    for (book, _, _, _) in parsed.books {
        artifacts.push(SnapshotArtifact::Book(book));
    }
    for (ledger, _, _, _) in parsed.ledgers {
        artifacts.push(SnapshotArtifact::Ledger(ledger));
    }
    let mut dissent_items = 0_usize;
    for (verdict, _) in parsed.legacy_verdicts {
        dissent_items += verdict.dissent.len();
        artifacts.push(SnapshotArtifact::Verdict(verdict));
    }
    for (verdict, _, _, _) in parsed.verdicts {
        dissent_items += verdict.dissent.len();
        artifacts.push(SnapshotArtifact::Verdict(VerdictArtifact::from(verdict)));
    }

    let human_participants = participants
        .iter()
        .filter(|participant| participant["kind"] == "human")
        .count();
    let bot_participants = participants
        .iter()
        .filter(|participant| participant["kind"] == "bot")
        .count();
    let messages = contributions
        .iter()
        .filter(|contribution| contribution.kind == "message")
        .count();
    let dispatches = contributions
        .iter()
        .filter(|contribution| contribution.kind == "dispatch")
        .count();
    let syntheses = contributions
        .iter()
        .filter(|contribution| contribution.kind == "synthesis")
        .count();
    let mut contribution_values = Vec::with_capacity(contributions.len());
    for contribution in &contributions {
        let mut value = serde_json::to_value(contribution)
            .map_err(|error| SubmissionError::Script(error.to_string()))?;
        if let Some(obj) = value.as_object_mut() {
            if collapsed_dispatch_ids.contains(&contribution.contribution_id) {
                obj.insert("in_collapsed_thread".to_owned(), json!(true));
            } else if let Some(brief_id) =
                synthesis_briefing_links.get(&contribution.contribution_id)
            {
                obj.insert("in_collapsed_thread".to_owned(), json!(false));
                obj.insert("linked_briefing_artifact_id".to_owned(), json!(brief_id));
            }
        }
        contribution_values.push(value);
    }

    Ok(RoomSnapshot {
        room: RoomDescriptor {
            room_id: metadata.room_id().to_string(),
            title: metadata.title().to_string(),
            profile: "night_wire".to_string(),
            owner_principal_id: metadata.owner_principal_id().to_string(),
            revision: metadata.revision().get(),
            created_at: metadata.created_at().to_string(),
        },
        mode: "synthetic".to_string(),
        synthetic: true,
        revision: metadata.revision().get(),
        watermark: SnapshotWatermark {
            event_seq: metadata.last_event_sequence(),
            captured_at: latest_timestamp.clone(),
        },
        counts: SnapshotCounts {
            participants: participants.len(),
            human_participants,
            bot_participants,
            contributions: contribution_values.len(),
            messages,
            dispatches,
            syntheses,
            evidence_items: evidence.len(),
            dissent_items,
        },
        participants,
        contributions: contribution_values,
        artifacts,
        evidence,
        filing: latest_filing.map(|(_, filing, _)| filing),
        generated_at: latest_timestamp,
        starters: Some(night_wire_starters_for_room(human_participants > 1)),
        thread_summaries: Some(thread_summaries),
        pins: Some(pins),
        rebrief_comparisons: if rebrief_comparisons.is_empty() {
            None
        } else {
            Some(rebrief_comparisons)
        },
    })
}

fn compute_latest_snapshot_timestamp(
    room_created_at: &str,
    latest_filing_ts: Option<&str>,
    parsed: &ParsedDeskResources,
) -> String {
    let mut best_raw = room_created_at.to_string();
    let mut best_dt: Option<DateTime<FixedOffset>> = DateTime::parse_from_rfc3339(&best_raw).ok();

    let mut consider = |candidate: &str| {
        if let Ok(parsed_dt) = DateTime::parse_from_rfc3339(candidate) {
            match best_dt {
                Some(current) if parsed_dt > current => {
                    best_dt = Some(parsed_dt);
                    best_raw = candidate.to_string();
                }
                None => {
                    best_dt = Some(parsed_dt);
                    best_raw = candidate.to_string();
                }
                _ => {}
            }
        }
    };

    if let Some(ts) = latest_filing_ts {
        consider(ts);
    }
    for sub in &parsed.desk_submissions {
        consider(&sub.result.generated_at);
    }
    for (_, _, ts) in &parsed.legacy_filings {
        consider(ts);
    }
    for entry in &parsed.mandates {
        consider(&entry.mandate.created_at);
    }
    for (briefing, _, _) in &parsed.briefings {
        consider(&briefing.created_at);
    }
    for (briefing, _, _) in &parsed.legacy_briefings {
        consider(&briefing.created_at);
    }
    for (book, _, _, _) in &parsed.books {
        consider(&book.created_at);
    }
    for (verdict, _, _, _) in &parsed.verdicts {
        consider(&verdict.created_at);
    }
    for (verdict, _) in &parsed.legacy_verdicts {
        consider(&verdict.created_at);
    }
    for (ledger, _, _, _) in &parsed.ledgers {
        consider(&ledger.created_at);
    }
    for contribution in &parsed.contributions {
        consider(&contribution.created_at);
    }
    for contribution in &parsed.legacy_contributions {
        consider(&contribution.created_at);
    }

    best_raw
}

fn resolve_live_participant_activities(
    parsed: &ParsedDeskResources,
    active_scenario: ScenarioId,
    active_mandate: MandateConfig,
    current_briefing_version: Option<u64>,
) -> Result<Option<Vec<ParticipantActivity>>, SubmissionError> {
    if current_briefing_version.is_none() {
        return Ok(None);
    }

    // If the latest filed desk submission matches the current briefing version and had
    // explicit `@agent` addressing, preserve its exact recorded participant activities.
    if let Some(latest_filed) = parsed
        .desk_submissions
        .iter()
        .filter(|sub| sub.result.status == SubmissionStatus::Filed)
        .max_by_key(|sub| sub.result.revision)
    {
        if latest_filed.briefing_version == current_briefing_version
            && !latest_filed.participant_activities.is_empty()
        {
            return Ok(Some(latest_filed.participant_activities.clone()));
        }
    }

    // Otherwise (for example after a mandate re-briefing bumped the briefing version),
    // compute the authoritative live activities from the active (scenario, mandate) cell.
    let resolved = resolve_scenario(active_scenario, active_mandate)
        .map_err(|error| SubmissionError::Script(error.to_string()))?;
    Ok(Some(resolved.participant_activities))
}

/// Wire-compatible envelope matching `night_wire_mandate.rs`'s durable JSON records
/// (`night_wire_mandate.rs` is outside `T605`'s file scope and remains untouched)
/// plus the desk-specific `night_wire_desk_submission` record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum DurableDeskResource {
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
    #[serde(rename = "night_wire_desk_submission")]
    DeskSubmission {
        scenario_id: Option<ScenarioId>,
        addressed_principal_ids: Vec<String>,
        briefing_version: Option<u64>,
        #[serde(default)]
        participant_activities: Vec<ParticipantActivity>,
        result: Box<SubmissionResult>,
    },
}

struct StoredMandateEntry {
    version: u64,
    supersedes: Option<String>,
    mandate: MandateArtifact,
    entity_revision: Revision,
    committed_result: Box<MandateUpdateResult>,
    comparison: Option<RebriefComparisonSummary>,
}

struct StoredDeskSubmissionEntry {
    scenario_id: Option<ScenarioId>,
    addressed_principal_ids: Vec<String>,
    briefing_version: Option<u64>,
    participant_activities: Vec<ParticipantActivity>,
    result: SubmissionResult,
}

struct ParsedDeskResources {
    mandates: Vec<StoredMandateEntry>,
    briefings: Vec<(BriefingArtifact, Revision, Vec<EvidenceArtifact>)>,
    books: Vec<(BookArtifact, u64, Option<String>, Revision)>,
    verdicts: Vec<(RebriefVerdictArtifact, u64, Option<String>, Revision)>,
    ledgers: Vec<(LedgerArtifact, u64, Option<String>, Revision)>,
    contributions: Vec<RebriefContribution>,
    desk_submissions: Vec<StoredDeskSubmissionEntry>,
    legacy_filings: Vec<(u64, FilingProgress, String)>,
    legacy_contributions: Vec<SnapshotContribution>,
    legacy_briefings: Vec<(BriefingArtifact, Revision, Vec<EvidenceArtifact>)>,
    legacy_verdicts: Vec<(VerdictArtifact, Revision)>,
}

impl ParsedDeskResources {
    fn current_mandate(&self) -> Option<&StoredMandateEntry> {
        self.mandates
            .iter()
            .rev()
            .find(|entry| entry.mandate.status == "current")
    }

    fn current_desk_briefing(&self) -> Option<&BriefingArtifact> {
        self.briefings
            .iter()
            .rev()
            .find(|(briefing, _, _)| briefing.status == "current")
            .map(|(briefing, _, _)| briefing)
    }

    fn has_current_desk_briefing(&self) -> bool {
        self.current_desk_briefing().is_some()
    }

    fn current_briefing(&self) -> Option<&BriefingArtifact> {
        self.current_desk_briefing().or_else(|| {
            self.legacy_briefings
                .iter()
                .rev()
                .find(|(briefing, _, _)| briefing.status == "current")
                .map(|(briefing, _, _)| briefing)
        })
    }

    fn current_book(&self) -> Option<&(BookArtifact, u64, Option<String>, Revision)> {
        self.books
            .iter()
            .rev()
            .find(|(book, _, _, _)| book.status == "current")
    }

    fn current_verdict_id(&self) -> Option<String> {
        self.verdicts
            .iter()
            .rev()
            .find(|(verdict, _, _, _)| verdict.status == "current")
            .map(|(verdict, _, _, _)| verdict.artifact_id.clone())
            .or_else(|| {
                self.legacy_verdicts
                    .iter()
                    .rev()
                    .find(|(verdict, _)| verdict.status == "current")
                    .map(|(verdict, _)| verdict.artifact_id.clone())
            })
    }

    fn current_ledger(&self) -> Option<&(LedgerArtifact, u64, Option<String>, Revision)> {
        self.ledgers
            .iter()
            .rev()
            .find(|(ledger, _, _, _)| ledger.status == "current")
    }

    fn active_mandate_config(&self) -> Result<MandateConfig, SubmissionError> {
        let Some(current) = self.current_mandate() else {
            return Ok(MandateConfig::default());
        };
        let risk_band = RiskBand::from_str(&current.mandate.risk_band)
            .map_err(|error| SubmissionError::Script(error.to_string()))?;
        let horizon = match current.mandate.horizon.as_deref() {
            Some(raw) => Horizon::from_str(raw)
                .map_err(|error| SubmissionError::Script(error.to_string()))?,
            None => MandateConfig::default().horizon,
        };
        let coverage = match current.mandate.coverage.as_deref() {
            Some(raw) => Coverage::from_str(raw)
                .map_err(|error| SubmissionError::Script(error.to_string()))?,
            None => MandateConfig::default().coverage,
        };
        Ok(MandateConfig::new(risk_band, horizon, coverage))
    }

    fn active_scenario(&self) -> ScenarioId {
        self.desk_submissions
            .iter()
            .filter(|entry| entry.result.status == SubmissionStatus::Filed)
            .max_by_key(|entry| entry.result.revision)
            .and_then(|entry| entry.scenario_id)
            .unwrap_or(ScenarioId::AaplEarnings)
    }

    fn next_mandate_version_mandate(&self) -> Result<u64, MandateError> {
        self.mandates
            .iter()
            .map(|entry| entry.version)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| {
                MandateError::CorruptState("mandate version counter overflow".to_string())
            })
    }

    fn next_briefing_version(&self) -> Result<u64, SubmissionError> {
        let desk_max = self
            .briefings
            .iter()
            .map(|(briefing, _, _)| briefing.version)
            .max()
            .unwrap_or(0);
        let legacy_max = self
            .legacy_briefings
            .iter()
            .map(|(briefing, _, _)| briefing.version)
            .max()
            .unwrap_or(0);
        desk_max
            .max(legacy_max)
            .checked_add(1)
            .ok_or_else(|| SubmissionError::Script("briefing version counter overflow".to_string()))
    }

    fn next_briefing_version_mandate(&self) -> Result<u64, MandateError> {
        self.next_briefing_version()
            .map_err(|error| MandateError::CorruptState(error.to_string()))
    }

    fn next_contribution_order(&self) -> Result<u64, SubmissionError> {
        let desk_max = self
            .contributions
            .iter()
            .map(|item| item.order)
            .max()
            .unwrap_or(0);
        let legacy_max = self
            .legacy_contributions
            .iter()
            .map(|item| item.order)
            .max()
            .unwrap_or(0);
        desk_max.max(legacy_max).checked_add(1).ok_or_else(|| {
            SubmissionError::Script("contribution order counter overflow".to_string())
        })
    }

    fn next_contribution_order_mandate(&self) -> Result<u64, MandateError> {
        self.next_contribution_order()
            .map_err(|error| MandateError::CorruptState(error.to_string()))
    }
}

fn parse_desk_resources(
    resources: &[RoomResourceState],
) -> Result<ParsedDeskResources, SubmissionError> {
    let mut parsed = ParsedDeskResources {
        mandates: Vec::new(),
        briefings: Vec::new(),
        books: Vec::new(),
        verdicts: Vec::new(),
        ledgers: Vec::new(),
        contributions: Vec::new(),
        desk_submissions: Vec::new(),
        legacy_filings: Vec::new(),
        legacy_contributions: Vec::new(),
        legacy_briefings: Vec::new(),
        legacy_verdicts: Vec::new(),
    };

    for resource in resources {
        let value: Value = serde_json::from_str(resource.state_json())
            .map_err(|error| SubmissionError::Script(error.to_string()))?;
        let Some(kind) = value.get("kind").and_then(Value::as_str) else {
            continue;
        };
        if LEGACY_STATE_KINDS.contains(&kind) {
            let legacy: DurableNightWireState = serde_json::from_value(value)
                .map_err(|error| SubmissionError::Script(error.to_string()))?;
            match legacy {
                DurableNightWireState::SubmissionProgress {
                    room_revision,
                    filing,
                } => {
                    let started_at = filing.started_at.clone();
                    parsed
                        .legacy_filings
                        .push((room_revision, filing, started_at));
                }
                DurableNightWireState::Submission { result } => {
                    parsed.legacy_filings.push((
                        result.revision,
                        result.filing,
                        result.generated_at,
                    ));
                }
                DurableNightWireState::Dispatch { contribution, .. } => {
                    parsed.legacy_contributions.push(*contribution);
                }
                DurableNightWireState::Briefing { briefing, evidence } => {
                    parsed
                        .legacy_briefings
                        .push((briefing, resource.revision(), evidence));
                }
                DurableNightWireState::Verdict { verdict } => {
                    parsed.legacy_verdicts.push((verdict, resource.revision()));
                }
            }
            continue;
        }
        if !DESK_AND_MANDATE_KINDS.contains(&kind) {
            continue;
        }
        let item: DurableDeskResource = serde_json::from_value(value)
            .map_err(|error| SubmissionError::Script(error.to_string()))?;
        match item {
            DurableDeskResource::Mandate {
                version,
                supersedes,
                mandate,
                committed_result,
                comparison,
            } => {
                parsed.mandates.push(StoredMandateEntry {
                    version,
                    supersedes,
                    mandate: *mandate,
                    entity_revision: resource.revision(),
                    committed_result,
                    comparison: comparison.map(|item| *item),
                });
            }
            DurableDeskResource::Book {
                version,
                supersedes,
                book,
            } => {
                parsed
                    .books
                    .push((*book, version, supersedes, resource.revision()));
            }
            DurableDeskResource::Briefing { briefing, evidence } => {
                parsed
                    .briefings
                    .push((*briefing, resource.revision(), evidence));
            }
            DurableDeskResource::Verdict {
                version,
                supersedes,
                verdict,
            } => {
                parsed
                    .verdicts
                    .push((*verdict, version, supersedes, resource.revision()));
            }
            DurableDeskResource::Ledger {
                version,
                supersedes,
                ledger,
            } => {
                parsed
                    .ledgers
                    .push((*ledger, version, supersedes, resource.revision()));
            }
            DurableDeskResource::Dispatch { contribution, .. } => {
                parsed.contributions.push(*contribution);
            }
            DurableDeskResource::DeskSubmission {
                scenario_id,
                addressed_principal_ids,
                briefing_version,
                participant_activities,
                result,
            } => {
                parsed.desk_submissions.push(StoredDeskSubmissionEntry {
                    scenario_id,
                    addressed_principal_ids,
                    briefing_version,
                    participant_activities,
                    result: *result,
                });
            }
        }
    }

    parsed.mandates.sort_by(|a, b| {
        a.version
            .cmp(&b.version)
            .then_with(|| a.mandate.artifact_id.cmp(&b.mandate.artifact_id))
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
    parsed.legacy_contributions.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.contribution_id.cmp(&b.contribution_id))
    });
    parsed.legacy_briefings.sort_by(|a, b| {
        a.0.version
            .cmp(&b.0.version)
            .then_with(|| a.0.artifact_id.cmp(&b.0.artifact_id))
    });
    parsed
        .legacy_verdicts
        .sort_by(|a, b| a.0.artifact_id.cmp(&b.0.artifact_id));
    parsed.desk_submissions.sort_by(|a, b| {
        a.result
            .revision
            .cmp(&b.result.revision)
            .then_with(|| a.result.submission_id.cmp(&b.result.submission_id))
    });

    Ok(parsed)
}

struct ValidatedDeskCommand {
    room_id: RoomId,
    actor_principal_id: PrincipalId,
    prompt: String,
    idempotency_key: IdempotencyKey,
    expected_revision: Option<Revision>,
    unmatchable_expected_revision: Option<u64>,
    starter_id: Option<ScenarioId>,
    addressed_principal_ids: Vec<String>,
    addressed_agents: Vec<NightWireAgent>,
}

fn validate_desk_command(
    command: &DeskSubmissionCommand,
) -> Result<ValidatedDeskCommand, SubmissionError> {
    let room_id = parse_contract_room_id(&command.room_id)?;
    let actor_principal_id = parse_contract_principal_id(&command.actor_principal_id)?;
    let prompt_len = command.prompt.chars().count();
    if prompt_len == 0 || prompt_len > 4000 {
        return Err(SubmissionError::InvalidRequest);
    }
    let idempotency_key = IdempotencyKey::parse(&command.idempotency_key)
        .map_err(|_| SubmissionError::InvalidRequest)?;

    let unmatchable_expected_revision = command
        .expected_revision
        .filter(|value| *value > i64::MAX as u64);
    let expected_revision = match command.expected_revision {
        Some(value) if value > i64::MAX as u64 => None,
        Some(value) => Some(Revision::new(value).map_err(|_| SubmissionError::InvalidRequest)?),
        None => None,
    };

    let starter_id = match command.starter_id.as_deref() {
        Some(raw) => Some(ScenarioId::from_str(raw).map_err(|_| SubmissionError::InvalidRequest)?),
        None => None,
    };

    let mut seen_addressed = BTreeSet::new();
    let mut addressed_agents = Vec::with_capacity(command.addressed_principal_ids.len());
    for principal_id in &command.addressed_principal_ids {
        if !is_contract_identifier(principal_id) || !seen_addressed.insert(principal_id.as_str()) {
            return Err(SubmissionError::InvalidRequest);
        }
        let agent = agent_from_principal_id(principal_id).ok_or(SubmissionError::InvalidRequest)?;
        addressed_agents.push(agent);
    }

    Ok(ValidatedDeskCommand {
        room_id,
        actor_principal_id,
        prompt: command.prompt.clone(),
        idempotency_key,
        expected_revision,
        unmatchable_expected_revision,
        starter_id,
        addressed_principal_ids: command.addressed_principal_ids.clone(),
        addressed_agents,
    })
}

struct ValidatedMandateCommand {
    room_id: RoomId,
    actor_principal_id: PrincipalId,
    risk_band: Option<RiskBand>,
    horizon: Option<Horizon>,
    coverage: Option<Coverage>,
    expected_revision: Option<u64>,
    idempotency_key: Option<IdempotencyKey>,
}

fn parse_valid_mandate_command(command: &MandateUpdateCommand) -> Option<ValidatedMandateCommand> {
    const MAX_ROOM_ID_LEN: usize = 240 - "/api/v1/rooms//mandate".len();
    let room_id = RoomId::parse(&command.room_id)
        .ok()
        .filter(|id| is_contract_identifier(id.as_str()) && id.as_str().len() <= MAX_ROOM_ID_LEN)?;
    let actor_principal_id = PrincipalId::parse(&command.actor_principal_id)
        .ok()
        .filter(|id| is_contract_identifier(id.as_str()))?;
    if command.risk_band.is_none() && command.horizon.is_none() && command.coverage.is_none() {
        return None;
    }
    let risk_band = match command.risk_band.as_deref() {
        None => None,
        Some(raw) => Some(RiskBand::from_str(raw).ok().filter(|v| v.value() == raw)?),
    };
    let horizon = match command.horizon.as_deref() {
        None => None,
        Some(raw) => Some(Horizon::from_str(raw).ok().filter(|v| v.value() == raw)?),
    };
    let coverage = match command.coverage.as_deref() {
        None => None,
        Some(raw) => Some(Coverage::from_str(raw).ok().filter(|v| v.value() == raw)?),
    };
    let idempotency_key = match command.idempotency_key.as_deref() {
        None => None,
        Some(raw) => Some(IdempotencyKey::parse(raw).ok()?),
    };
    Some(ValidatedMandateCommand {
        room_id,
        actor_principal_id,
        risk_band,
        horizon,
        coverage,
        expected_revision: command.expected_revision,
        idempotency_key,
    })
}

fn mandate_update_request_fingerprint(
    validated: &ValidatedMandateCommand,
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

fn synthesize_default_mandate_via_finance(
    room_id: &str,
    config: MandateConfig,
    occurred_at: &str,
) -> Result<MandateArtifact, MandateError> {
    let ctx = RebriefContext {
        room_id: room_id.to_string(),
        mandate: config,
        mandate_version: 1,
        briefing_version: 1,
        prior_mandate_id: None,
        prior_briefing_id: None,
        next_contribution_order: 1,
        occurred_at: occurred_at.to_string(),
        id_suffix: "default".to_string(),
    };
    Ok(FinanceRebriefGenerator.generate(&ctx)?.mandate)
}

fn desk_request_fingerprint(
    command: &DeskSubmissionCommand,
    validated: &ValidatedDeskCommand,
) -> Result<RequestFingerprint, SubmissionError> {
    let bytes = serde_json::to_vec(&json!({
        "room_id": validated.room_id.as_str(),
        "prompt": command.prompt,
        "expected_revision": command.expected_revision,
        "starter_id": command.starter_id,
        "addressed_principal_ids": command.addressed_principal_ids,
    }))
    .map_err(|error| SubmissionError::Script(error.to_string()))?;
    Ok(RequestFingerprint::from_bytes(bytes))
}

#[allow(clippy::too_many_arguments)]
fn build_filed_desk_batch(
    validated: &ValidatedDeskCommand,
    fingerprint: &RequestFingerprint,
    cas_revision: Revision,
    suffix: &str,
    submission_id: &str,
    occurred_at: &str,
    actor_author: PrincipalAttribution,
    resolved: &ResolvedScenario,
    parsed: &ParsedDeskResources,
) -> Result<
    (
        CreateResourceMutation,
        Vec<UpdateResourceMutation>,
        Vec<CreateResourceMutation>,
    ),
    SubmissionError,
> {
    let mut event_seq = 0_usize;
    let mut next_event_id = || -> Result<EventId, SubmissionError> {
        event_seq += 1;
        EventId::parse(format!("evt_nw_desk_{suffix}.{event_seq:04}"))
            .map_err(|_| SubmissionError::InvalidRequest)
    };

    let briefing_version = parsed.next_briefing_version()?;
    let base_order = parsed.next_contribution_order()?;
    let needs_mandate_seed = parsed.current_mandate().is_none();
    let needs_book_seed = parsed.current_book().is_none();

    let brief_id = format!("brief_nw_{suffix}");
    let verdict_id = format!("verdict_nw_{suffix}");
    let ledger_id = format!("ledger_nw_{suffix}");
    let mandate_id = format!("mandate_nw_{suffix}");
    let book_id = format!("book_nw_{suffix}");

    // Reuse FinanceRebriefGenerator when seeding initial MandateArtifact / BookArtifact.
    let seeded_finance_bundle = if needs_mandate_seed || needs_book_seed {
        let seed_ctx = RebriefContext {
            room_id: validated.room_id.as_str().to_string(),
            mandate: resolved.mandate,
            mandate_version: 1,
            briefing_version,
            prior_mandate_id: None,
            prior_briefing_id: None,
            next_contribution_order: base_order,
            occurred_at: occurred_at.to_string(),
            id_suffix: suffix.to_string(),
        };
        Some(
            FinanceRebriefGenerator
                .generate(&seed_ctx)
                .map_err(|error| SubmissionError::Script(error.to_string()))?,
        )
    } else {
        None
    };

    // Filter specialist dispatches when explicit `@agent` addressing is supplied.
    let selected_dispatches: Vec<&terminalq_finance::ResolvedDispatch> =
        if validated.addressed_agents.is_empty() {
            resolved.dispatches.iter().collect()
        } else {
            resolved
                .dispatches
                .iter()
                .filter(|dispatch| validated.addressed_agents.contains(&dispatch.agent))
                .collect()
        };
    if selected_dispatches.is_empty() {
        return Err(SubmissionError::InvalidRequest);
    }

    // Build human prompt message contribution + specialist dispatches + ATLAS synthesis.
    let human_contribution_id = format!("ctb_msg_{suffix}");
    let human_contribution = RebriefContribution {
        contribution_id: human_contribution_id.clone(),
        room_id: validated.room_id.as_str().to_string(),
        order: base_order,
        author: actor_author,
        kind: "message".to_string(),
        title: resolved.label.clone(),
        summary: validated.prompt.clone(),
        body: validated.prompt.clone(),
        status: "filed".to_string(),
        stance: None,
        revision: 1,
        created_at: occurred_at.to_string(),
        evidence_ids: Vec::new(),
        linked_contribution_ids: Vec::new(),
        latency_ms: None,
        latency_display: None,
        dissent: Some(false),
        query: None,
        in_collapsed_thread: Some(false),
        linked_briefing_artifact_id: None,
    };

    let mut contributions = Vec::with_capacity(selected_dispatches.len() + 2);
    contributions.push(human_contribution);

    let mut dispatch_summaries = Vec::with_capacity(selected_dispatches.len());
    let mut dispatch_contribution_ids = Vec::with_capacity(selected_dispatches.len());
    let mut prior_specialist_ids = Vec::with_capacity(selected_dispatches.len());

    for (index, dispatch) in selected_dispatches.iter().enumerate() {
        let order = base_order
            .checked_add(u64::try_from(index + 1).unwrap_or(1))
            .ok_or_else(|| {
                SubmissionError::Script("contribution order counter overflow".to_string())
            })?;
        let contribution_id = format!(
            "ctb_{}_{}",
            dispatch.agent.callsign().to_ascii_lowercase(),
            suffix
        );
        let mut linked = vec![human_contribution_id.clone()];
        if dispatch.agent == NightWireAgent::Atlas {
            linked.extend(prior_specialist_ids.iter().cloned());
        } else {
            prior_specialist_ids.push(contribution_id.clone());
        }
        let contribution = build_dispatch_contribution(
            &contribution_id,
            validated.room_id.as_str(),
            order,
            dispatch,
            occurred_at,
            suffix,
            linked,
        );
        dispatch_summaries.push(DispatchSummary {
            contribution_id: contribution.contribution_id.clone(),
            author: contribution.author.clone(),
            title: contribution.title.clone(),
            summary: contribution.summary.clone(),
            stance: dispatch_stance_str(dispatch.stance).to_string(),
        });
        dispatch_contribution_ids.push(contribution_id);
        contributions.push(contribution);
    }

    let synthesis_order = base_order
        .checked_add(u64::try_from(selected_dispatches.len() + 1).unwrap_or(1))
        .ok_or_else(|| {
            SubmissionError::Script("contribution order counter overflow".to_string())
        })?;
    let synthesis_id = format!("ctb_synthesis_{suffix}");
    let synthesis = build_synthesis_contribution(
        &synthesis_id,
        validated.room_id.as_str(),
        synthesis_order,
        resolved,
        occurred_at,
        suffix,
        dispatch_contribution_ids.clone(),
    );
    contributions.push(synthesis);

    let mut briefing_contribution_ids = dispatch_contribution_ids;
    briefing_contribution_ids.push(synthesis_id);

    let evidence =
        build_evidence_artifacts(validated.room_id.as_str(), resolved, occurred_at, suffix);
    let lede_evidence_ids: Vec<String> = resolved
        .lede
        .sources
        .iter()
        .map(|src| suffixed_id(&src.evidence_id, suffix))
        .collect();

    let prior_briefing_id = parsed
        .current_briefing()
        .map(|briefing| briefing.artifact_id.clone());
    let briefing = BriefingArtifact {
        artifact_id: brief_id.clone(),
        room_id: validated.room_id.as_str().to_string(),
        kind: "briefing".to_string(),
        revision: 1,
        created_at: occurred_at.to_string(),
        title: resolved.lede.headline.clone(),
        lede: resolved.lede.body.clone(),
        version: briefing_version,
        status: "current".to_string(),
        supersedes: prior_briefing_id,
        contribution_ids: briefing_contribution_ids,
        evidence_ids: lede_evidence_ids,
    };

    let include_vigil_dissent = validated.addressed_agents.is_empty()
        || validated.addressed_agents.contains(&NightWireAgent::Vigil);
    let verdict = build_verdict_artifact_from_resolved(
        &verdict_id,
        validated.room_id.as_str(),
        resolved,
        occurred_at,
        suffix,
        include_vigil_dissent,
    );
    let ledger = build_ledger_artifact_from_resolved(
        &ledger_id,
        validated.room_id.as_str(),
        resolved,
        occurred_at,
        suffix,
    );

    let mut artifact_ids = Vec::with_capacity(5);
    if needs_mandate_seed {
        artifact_ids.push(mandate_id.clone());
    }
    if needs_book_seed {
        artifact_ids.push(book_id.clone());
    }
    artifact_ids.push(brief_id.clone());
    artifact_ids.push(verdict_id.clone());
    artifact_ids.push(ledger_id.clone());

    let route_label = if validated.addressed_agents.is_empty() {
        "Convening five Night Wire specialists".to_string()
    } else {
        let callsigns = selected_dispatches
            .iter()
            .map(|dispatch| dispatch.agent.callsign())
            .collect::<Vec<_>>()
            .join(", ");
        format!("Convening addressed specialists: {callsigns}")
    };
    let step_route_id = format!("step_nw_route_{suffix}");
    let step_publish_id = format!("step_nw_publish_{suffix}");
    let filing = FilingProgress {
        submission_id: submission_id.to_string(),
        room_id: validated.room_id.as_str().to_string(),
        status: SubmissionStatus::Filed,
        steps: vec![
            FilingStep {
                step_id: step_route_id.clone(),
                label: route_label.clone(),
                status: "complete".to_string(),
                started_at: Some(occurred_at.to_string()),
                completed_at: Some(occurred_at.to_string()),
            },
            FilingStep {
                step_id: step_publish_id.clone(),
                label: "Publishing briefing and conflict-first ledger".to_string(),
                status: "complete".to_string(),
                started_at: Some(occurred_at.to_string()),
                completed_at: Some(occurred_at.to_string()),
            },
        ],
        started_at: occurred_at.to_string(),
        completed_at: Some(occurred_at.to_string()),
        scope_explanation: None,
        starter_id: Some(resolved.starter_id.clone()),
        convened_ms: Some(resolved.convened_ms),
    };

    let result = SubmissionResult {
        submission_id: submission_id.to_string(),
        room_id: validated.room_id.as_str().to_string(),
        status: SubmissionStatus::Filed,
        scope_explanation: None,
        revision: 0, // Materialized atomically inside SQLite transaction.
        filing,
        dispatches: dispatch_summaries,
        artifact_ids,
        lede: Some(resolved.lede.body.clone()),
        generated_at: occurred_at.to_string(),
    };

    let participant_activities =
        compute_submission_participant_activities(resolved, &validated.addressed_agents);

    let lead_state = DurableDeskResource::DeskSubmission {
        scenario_id: Some(resolved.scenario_id),
        addressed_principal_ids: validated.addressed_principal_ids.clone(),
        briefing_version: Some(briefing_version),
        participant_activities,
        result: Box::new(result),
    };
    let lead_events = vec![
        NewEvent::new(
            next_event_id()?,
            "submission.filing",
            json!({
                "submission_id": submission_id,
                "step_id": step_route_id,
                "label": route_label,
                "status": "complete",
            })
            .to_string(),
            occurred_at,
        )
        .map_err(map_mutation_error)?,
        NewEvent::new(
            next_event_id()?,
            "submission.filing",
            json!({
                "submission_id": submission_id,
                "step_id": step_publish_id,
                "label": "Publishing briefing and conflict-first ledger",
                "status": "complete",
            })
            .to_string(),
            occurred_at,
        )
        .map_err(map_mutation_error)?,
    ];
    let lead_create = CreateResourceMutation {
        actor_principal_id: validated.actor_principal_id.clone(),
        operation: DESK_SUBMIT_OPERATION.to_string(),
        idempotency_key: validated.idempotency_key.clone(),
        request_fingerprint: fingerprint.clone(),
        room_id: validated.room_id.clone(),
        resource_id: ResourceId::parse(submission_id)
            .map_err(|_| SubmissionError::InvalidRequest)?,
        expected_room_revision: Some(cas_revision),
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: Some("/result/revision".to_string()),
        state_json: serde_json::to_string(&lead_state)
            .map_err(|error| SubmissionError::Script(error.to_string()))?,
        occurred_at: occurred_at.to_string(),
        events: lead_events,
    };

    // Supersede all prior active briefings & verdicts (both desk and legacy) and prior ledger
    // without deleting history.
    let mut updates = Vec::new();
    append_briefing_and_verdict_supersessions(
        &validated.room_id,
        &validated.actor_principal_id,
        parsed,
        occurred_at,
        &mut next_event_id,
        &mut updates,
    )?;
    if let Some((prior_ledger, prior_version, prior_supersedes, prior_entity_rev)) =
        parsed.current_ledger()
    {
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| SubmissionError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_ledger.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableDeskResource::Ledger {
            version: *prior_version,
            supersedes: prior_supersedes.clone(),
            ledger: Box::new(superseded),
        };
        updates.push(build_superseded_update(
            &validated.room_id,
            &validated.actor_principal_id,
            &prior_ledger.artifact_id,
            "ledger",
            next_rev,
            *prior_version,
            &state,
            occurred_at,
            next_event_id()?,
        )?);
    }

    // Trailing creates: initial mandate & book (if unseeded), contributions, briefing, verdict, ledger.
    let mut trailing_creates = Vec::with_capacity(contributions.len() + 5);

    if needs_mandate_seed {
        let mandate = seeded_finance_bundle
            .as_ref()
            .expect("seeded finance bundle present")
            .mandate
            .clone();
        let committed_mandate_result = MandateUpdateResult {
            mandate: mandate.clone(),
            room_revision: 0, // Materialized atomically inside SQLite transaction.
            changed: true,
            rebrief_status: RebriefStatus::Completed,
            superseded_artifact_id: None,
            briefing_artifact_id: Some(brief_id.clone()),
        };
        let mandate_state = DurableDeskResource::Mandate {
            version: 1,
            supersedes: None,
            mandate: Box::new(mandate.clone()),
            committed_result: Box::new(committed_mandate_result),
            comparison: None,
        };
        let mandate_events = vec![
            NewEvent::new(
                next_event_id()?,
                "mandate.updated",
                json!({
                    "artifact_id": mandate.artifact_id,
                    "revision": 1,
                    "risk_band": mandate.risk_band,
                    "horizon": mandate.horizon.as_deref().unwrap_or(resolved.mandate.horizon.value()),
                    "coverage": mandate.coverage.as_deref().unwrap_or(resolved.mandate.coverage.value()),
                    "summary": mandate.summary.as_deref().unwrap_or(&resolved.mandate_summary),
                    "rebrief_status": "completed",
                    "superseded_artifact_id": null,
                    "briefing_artifact_id": Some(&brief_id),
                })
                .to_string(),
                occurred_at,
            )
            .map_err(map_mutation_error)?,
            NewEvent::new(
                next_event_id()?,
                "artifact.published",
                json!({
                    "artifact_id": mandate.artifact_id,
                    "artifact_kind": "mandate",
                    "revision": 1,
                    "version": 1,
                    "status": "current",
                })
                .to_string(),
                occurred_at,
            )
            .map_err(map_mutation_error)?,
        ];
        trailing_creates.push(CreateResourceMutation {
            actor_principal_id: validated.actor_principal_id.clone(),
            operation: format!("{DESK_SUBMIT_OPERATION}.mandate"),
            idempotency_key: validated.idempotency_key.clone(),
            request_fingerprint: fingerprint.clone(),
            room_id: validated.room_id.clone(),
            resource_id: ResourceId::parse(&mandate_id)
                .map_err(|_| SubmissionError::InvalidRequest)?,
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: Some("/committed_result/room_revision".to_string()),
            state_json: serde_json::to_string(&mandate_state)
                .map_err(|error| SubmissionError::Script(error.to_string()))?,
            occurred_at: occurred_at.to_string(),
            events: mandate_events,
        });
    }

    if needs_book_seed {
        let book = seeded_finance_bundle
            .expect("seeded finance bundle present")
            .book;
        let book_state = DurableDeskResource::Book {
            version: 1,
            supersedes: None,
            book: Box::new(book),
        };
        trailing_creates.push(build_artifact_trailing_create(
            &validated.room_id,
            &validated.actor_principal_id,
            format!("{DESK_SUBMIT_OPERATION}.book"),
            &validated.idempotency_key,
            fingerprint,
            &book_id,
            "book",
            1,
            &book_state,
            occurred_at,
            next_event_id()?,
        )?);
    }

    for (index, contribution) in contributions.iter().enumerate() {
        trailing_creates.push(build_contribution_trailing_create(
            &validated.room_id,
            &validated.actor_principal_id,
            format!("{DESK_SUBMIT_OPERATION}.contribution.{index}"),
            &validated.idempotency_key,
            fingerprint,
            briefing_version,
            contribution,
            occurred_at,
            next_event_id()?,
        )?);
    }

    let briefing_state = DurableDeskResource::Briefing {
        briefing: Box::new(briefing),
        evidence,
    };
    trailing_creates.push(build_artifact_trailing_create(
        &validated.room_id,
        &validated.actor_principal_id,
        format!("{DESK_SUBMIT_OPERATION}.briefing"),
        &validated.idempotency_key,
        fingerprint,
        &brief_id,
        "briefing",
        briefing_version,
        &briefing_state,
        occurred_at,
        next_event_id()?,
    )?);

    let verdict_state = DurableDeskResource::Verdict {
        version: briefing_version,
        supersedes: parsed.current_verdict_id(),
        verdict: Box::new(verdict),
    };
    trailing_creates.push(build_artifact_trailing_create(
        &validated.room_id,
        &validated.actor_principal_id,
        format!("{DESK_SUBMIT_OPERATION}.verdict"),
        &validated.idempotency_key,
        fingerprint,
        &verdict_id,
        "verdict",
        briefing_version,
        &verdict_state,
        occurred_at,
        next_event_id()?,
    )?);

    let ledger_state = DurableDeskResource::Ledger {
        version: briefing_version,
        supersedes: parsed
            .current_ledger()
            .map(|(l, _, _, _)| l.artifact_id.clone()),
        ledger: Box::new(ledger),
    };
    trailing_creates.push(build_artifact_trailing_create(
        &validated.room_id,
        &validated.actor_principal_id,
        format!("{DESK_SUBMIT_OPERATION}.ledger"),
        &validated.idempotency_key,
        fingerprint,
        &ledger_id,
        "ledger",
        briefing_version,
        &ledger_state,
        occurred_at,
        next_event_id()?,
    )?);

    Ok((lead_create, updates, trailing_creates))
}

#[allow(clippy::too_many_arguments)]
fn build_mandate_atomic_batch(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    idempotency_key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    cas_revision: Revision,
    ctx: &RebriefContext,
    bundle: &GeneratedRebriefBundle,
    parsed: &ParsedDeskResources,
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
    .map_err(map_mandate_mutation_error)?;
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
    .map_err(map_mandate_mutation_error)?;

    let lead_state = DurableDeskResource::Mandate {
        version: ctx.mandate_version,
        supersedes: ctx.prior_mandate_id.clone(),
        mandate: Box::new(bundle.mandate.clone()),
        committed_result: Box::new(committed_result),
        comparison: comparison.map(Box::new),
    };
    let lead_create = CreateResourceMutation {
        actor_principal_id: actor_principal_id.clone(),
        operation: MANDATE_UPDATE_OPERATION.to_string(),
        idempotency_key: idempotency_key.clone(),
        request_fingerprint: fingerprint.clone(),
        room_id: room_id.clone(),
        resource_id: ResourceId::parse(&bundle.mandate.artifact_id).map_err(|_| {
            MandateError::CorruptState("generated mandate artifact id is invalid".to_string())
        })?,
        expected_room_revision: Some(cas_revision),
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: Some("/committed_result/room_revision".to_string()),
        state_json: serde_json::to_string(&lead_state)
            .map_err(|error| MandateError::CorruptState(error.to_string()))?,
        occurred_at: ctx.occurred_at.clone(),
        events: vec![mandate_updated_event, mandate_published_event],
    };

    let mut updates = Vec::new();
    if let Some(prior_mandate) = parsed.current_mandate() {
        let next_rev = prior_mandate
            .entity_revision
            .checked_next()
            .map_err(|_| MandateError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_mandate.mandate.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableDeskResource::Mandate {
            version: prior_mandate.version,
            supersedes: prior_mandate.supersedes.clone(),
            mandate: Box::new(superseded),
            committed_result: prior_mandate.committed_result.clone(),
            comparison: prior_mandate.comparison.clone().map(Box::new),
        };
        updates.push(
            build_superseded_update(
                room_id,
                actor_principal_id,
                &prior_mandate.mandate.artifact_id,
                "mandate",
                next_rev,
                prior_mandate.version,
                &state,
                &ctx.occurred_at,
                next_event_id()?,
            )
            .map_err(|error| MandateError::CorruptState(error.to_string()))?,
        );
    }
    if let Some((prior_book, prior_version, prior_supersedes, prior_entity_rev)) =
        parsed.current_book()
    {
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| MandateError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_book.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableDeskResource::Book {
            version: *prior_version,
            supersedes: prior_supersedes.clone(),
            book: Box::new(superseded),
        };
        updates.push(
            build_superseded_update(
                room_id,
                actor_principal_id,
                &prior_book.artifact_id,
                "book",
                next_rev,
                *prior_version,
                &state,
                &ctx.occurred_at,
                next_event_id()?,
            )
            .map_err(|error| MandateError::CorruptState(error.to_string()))?,
        );
    }
    let mut sub_event_id = || -> Result<EventId, SubmissionError> {
        next_event_id().map_err(|error| SubmissionError::Script(error.to_string()))
    };
    append_briefing_and_verdict_supersessions(
        room_id,
        actor_principal_id,
        parsed,
        &ctx.occurred_at,
        &mut sub_event_id,
        &mut updates,
    )
    .map_err(|error| match error {
        SubmissionError::Persistence(err) => MandateError::Persistence(err),
        other => MandateError::CorruptState(other.to_string()),
    })?;
    if let Some((prior_ledger, prior_version, prior_supersedes, prior_entity_rev)) =
        parsed.current_ledger()
    {
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| MandateError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_ledger.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableDeskResource::Ledger {
            version: *prior_version,
            supersedes: prior_supersedes.clone(),
            ledger: Box::new(superseded),
        };
        updates.push(
            build_superseded_update(
                room_id,
                actor_principal_id,
                &prior_ledger.artifact_id,
                "ledger",
                next_rev,
                *prior_version,
                &state,
                &ctx.occurred_at,
                next_event_id()?,
            )
            .map_err(|error| MandateError::CorruptState(error.to_string()))?,
        );
    }

    let mut trailing_creates = Vec::with_capacity(4 + bundle.contributions.len());

    let book_state = DurableDeskResource::Book {
        version: ctx.mandate_version,
        supersedes: parsed
            .current_book()
            .map(|(b, _, _, _)| b.artifact_id.clone()),
        book: Box::new(bundle.book.clone()),
    };
    trailing_creates.push(
        build_artifact_trailing_create(
            room_id,
            actor_principal_id,
            format!("{MANDATE_UPDATE_OPERATION}.book"),
            idempotency_key,
            fingerprint,
            &bundle.book.artifact_id,
            "book",
            ctx.mandate_version,
            &book_state,
            &ctx.occurred_at,
            next_event_id()?,
        )
        .map_err(|error| MandateError::CorruptState(error.to_string()))?,
    );

    for (index, contribution) in bundle.contributions.iter().enumerate() {
        trailing_creates.push(
            build_contribution_trailing_create(
                room_id,
                actor_principal_id,
                format!("{MANDATE_UPDATE_OPERATION}.dispatch.{index}"),
                idempotency_key,
                fingerprint,
                ctx.briefing_version,
                contribution,
                &ctx.occurred_at,
                next_event_id()?,
            )
            .map_err(|error| MandateError::CorruptState(error.to_string()))?,
        );
    }

    let briefing_state = DurableDeskResource::Briefing {
        briefing: Box::new(bundle.briefing.clone()),
        evidence: bundle.evidence.clone(),
    };
    trailing_creates.push(
        build_artifact_trailing_create(
            room_id,
            actor_principal_id,
            format!("{MANDATE_UPDATE_OPERATION}.briefing"),
            idempotency_key,
            fingerprint,
            &bundle.briefing.artifact_id,
            "briefing",
            bundle.briefing.version,
            &briefing_state,
            &ctx.occurred_at,
            next_event_id()?,
        )
        .map_err(|error| MandateError::CorruptState(error.to_string()))?,
    );

    let verdict_state = DurableDeskResource::Verdict {
        version: ctx.briefing_version,
        supersedes: parsed.current_verdict_id(),
        verdict: Box::new(bundle.verdict.clone()),
    };
    trailing_creates.push(
        build_artifact_trailing_create(
            room_id,
            actor_principal_id,
            format!("{MANDATE_UPDATE_OPERATION}.verdict"),
            idempotency_key,
            fingerprint,
            &bundle.verdict.artifact_id,
            "verdict",
            ctx.briefing_version,
            &verdict_state,
            &ctx.occurred_at,
            next_event_id()?,
        )
        .map_err(|error| MandateError::CorruptState(error.to_string()))?,
    );

    let ledger_state = DurableDeskResource::Ledger {
        version: ctx.briefing_version,
        supersedes: parsed
            .current_ledger()
            .map(|(l, _, _, _)| l.artifact_id.clone()),
        ledger: Box::new(bundle.ledger.clone()),
    };
    trailing_creates.push(
        build_artifact_trailing_create(
            room_id,
            actor_principal_id,
            format!("{MANDATE_UPDATE_OPERATION}.ledger"),
            idempotency_key,
            fingerprint,
            &bundle.ledger.artifact_id,
            "ledger",
            ctx.briefing_version,
            &ledger_state,
            &ctx.occurred_at,
            next_event_id()?,
        )
        .map_err(|error| MandateError::CorruptState(error.to_string()))?,
    );

    Ok((lead_create, updates, trailing_creates))
}

#[allow(clippy::too_many_arguments)]
fn build_contribution_trailing_create(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    operation: String,
    idempotency_key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    briefing_version: u64,
    contribution: &RebriefContribution,
    occurred_at: &str,
    event_id: EventId,
) -> Result<CreateResourceMutation, SubmissionError> {
    let mut author_json = json!({
        "principal_id": contribution.author.principal_id,
        "kind": contribution.author.kind,
        "display_name": contribution.author.display_name,
    });
    if let Some(handle) = contribution.author.handle.as_deref() {
        author_json["handle"] = json!(handle);
    }
    let contribution_event = NewEvent::new(
        event_id,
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
        occurred_at,
    )
    .map_err(map_mutation_error)?;
    let dispatch_state = DurableDeskResource::Dispatch {
        briefing_version,
        contribution: Box::new(contribution.clone()),
    };
    Ok(CreateResourceMutation {
        actor_principal_id: actor_principal_id.clone(),
        operation,
        idempotency_key: idempotency_key.clone(),
        request_fingerprint: fingerprint.clone(),
        room_id: room_id.clone(),
        resource_id: ResourceId::parse(&contribution.contribution_id)
            .map_err(|_| SubmissionError::InvalidRequest)?,
        expected_room_revision: None,
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json: serde_json::to_string(&dispatch_state)
            .map_err(|error| SubmissionError::Script(error.to_string()))?,
        occurred_at: occurred_at.to_string(),
        events: vec![contribution_event],
    })
}

fn build_unsupported_desk_create(
    validated: &ValidatedDeskCommand,
    fingerprint: &RequestFingerprint,
    cas_revision: Revision,
    suffix: &str,
    submission_id: &str,
    occurred_at: &str,
    scope_explanation: &str,
) -> Result<CreateResourceMutation, SubmissionError> {
    let result = SubmissionResult {
        submission_id: submission_id.to_string(),
        room_id: validated.room_id.as_str().to_string(),
        status: SubmissionStatus::Unsupported,
        scope_explanation: Some(scope_explanation.to_string()),
        revision: 0, // Materialized atomically inside SQLite transaction.
        filing: FilingProgress {
            submission_id: submission_id.to_string(),
            room_id: validated.room_id.as_str().to_string(),
            status: SubmissionStatus::Unsupported,
            steps: Vec::new(),
            started_at: occurred_at.to_string(),
            completed_at: None,
            scope_explanation: Some(scope_explanation.to_string()),
            starter_id: None,
            convened_ms: None,
        },
        dispatches: Vec::new(),
        artifact_ids: Vec::new(),
        lede: None,
        generated_at: occurred_at.to_string(),
    };
    let state = DurableDeskResource::DeskSubmission {
        scenario_id: None,
        addressed_principal_ids: validated.addressed_principal_ids.clone(),
        briefing_version: None,
        participant_activities: Vec::new(),
        result: Box::new(result),
    };
    let event = NewEvent::new(
        EventId::parse(format!("evt_nw_desk_{suffix}.0001"))
            .map_err(|_| SubmissionError::InvalidRequest)?,
        "submission.filing",
        json!({
            "submission_id": submission_id,
            "step_id": format!("step_nw_scope_{suffix}"),
            "label": "Unsupported synthetic prompt",
            "status": "skipped",
        })
        .to_string(),
        occurred_at,
    )
    .map_err(map_mutation_error)?;

    Ok(CreateResourceMutation {
        actor_principal_id: validated.actor_principal_id.clone(),
        operation: DESK_SUBMIT_OPERATION.to_string(),
        idempotency_key: validated.idempotency_key.clone(),
        request_fingerprint: fingerprint.clone(),
        room_id: validated.room_id.clone(),
        resource_id: ResourceId::parse(submission_id)
            .map_err(|_| SubmissionError::InvalidRequest)?,
        expected_room_revision: Some(cas_revision),
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: Some("/result/revision".to_string()),
        state_json: serde_json::to_string(&state)
            .map_err(|error| SubmissionError::Script(error.to_string()))?,
        occurred_at: occurred_at.to_string(),
        events: vec![event],
    })
}

fn compute_submission_participant_activities(
    resolved: &ResolvedScenario,
    addressed_agents: &[NightWireAgent],
) -> Vec<ParticipantActivity> {
    if addressed_agents.is_empty() {
        return resolved.participant_activities.clone();
    }
    let scenario_map: BTreeMap<&str, &ParticipantActivity> = resolved
        .participant_activities
        .iter()
        .map(|entry| (entry.agent.principal_id(), entry))
        .collect();
    NightWireAgent::ALL
        .into_iter()
        .map(|agent| {
            let addressed = addressed_agents.contains(&agent);
            if addressed {
                if let Some(entry) = scenario_map.get(agent.principal_id()) {
                    return (*entry).clone();
                }
            }
            if agent == NightWireAgent::Atlas {
                return ParticipantActivity {
                    agent,
                    principal_id: agent.principal_id().to_string(),
                    activity: "wrote the lede".to_string(),
                    activity_status: ParticipantActivityStatus::Ready,
                };
            }
            ParticipantActivity {
                agent,
                principal_id: agent.principal_id().to_string(),
                activity: agent.default_activity().to_string(),
                activity_status: ParticipantActivityStatus::Watching,
            }
        })
        .collect()
}

fn build_evidence_artifacts(
    room_id: &str,
    resolved: &ResolvedScenario,
    retrieved_at: &str,
    suffix: &str,
) -> Vec<EvidenceArtifact> {
    resolved
        .all_sources()
        .into_iter()
        .map(|src: SourceRef| EvidenceArtifact {
            evidence_id: suffixed_id(&src.evidence_id, suffix),
            room_id: room_id.to_string(),
            source_name: src.label,
            source_kind: evidence_source_kind_str(src.source_kind).to_string(),
            title: src.title,
            locator: src.locator,
            excerpt: src.detail,
            observation_time: src.observation_time,
            retrieved_at: retrieved_at.to_string(),
        })
        .collect()
}

fn build_ledger_artifact_from_resolved(
    artifact_id: &str,
    room_id: &str,
    resolved: &ResolvedScenario,
    created_at: &str,
    suffix: &str,
) -> LedgerArtifact {
    let provenance_entries: Vec<ProvenanceLedgerEntry> = resolved
        .ledger
        .provenance_entries
        .iter()
        .map(|entry| ProvenanceLedgerEntry {
            entry_id: suffixed_id(&entry.entry_id, suffix),
            tag: entry.tag.clone(),
            text: entry.text.clone(),
            status: provenance_status_str(entry.status).to_string(),
            recorded_at: entry.recorded_at.clone(),
            evidence_ids: entry
                .evidence_ids
                .iter()
                .map(|id| suffixed_id(id, suffix))
                .collect(),
        })
        .collect();

    LedgerArtifact {
        artifact_id: artifact_id.to_string(),
        room_id: room_id.to_string(),
        kind: "ledger".to_string(),
        revision: 1,
        created_at: created_at.to_string(),
        entries: Vec::new(),
        status: "current".to_string(),
        source_count: Some(usize::try_from(resolved.ledger.source_count).unwrap_or(0)),
        conflict_count: Some(usize::try_from(resolved.ledger.conflict_count).unwrap_or(0)),
        provenance_entries: Some(provenance_entries),
        note: Some(resolved.ledger.note.clone()),
    }
}

fn build_verdict_artifact_from_resolved(
    artifact_id: &str,
    room_id: &str,
    resolved: &ResolvedScenario,
    created_at: &str,
    suffix: &str,
    include_dissent: bool,
) -> RebriefVerdictArtifact {
    let dissent = if include_dissent {
        vec![DurableDissentItem {
            dissent_id: suffixed_id(&resolved.lede.dissent.dissent_id, suffix),
            contributor: bot_attribution(resolved.lede.dissent.agent),
            label: dissent_label_str(resolved.lede.dissent.label).to_string(),
            position: resolved.lede.dissent.position.clone(),
            rationale: resolved.lede.dissent.rationale.clone(),
            evidence_ids: resolved
                .lede
                .dissent
                .evidence_ids
                .iter()
                .map(|id| suffixed_id(id, suffix))
                .collect(),
        }]
    } else {
        Vec::new()
    };

    RebriefVerdictArtifact {
        artifact_id: artifact_id.to_string(),
        room_id: room_id.to_string(),
        kind: "verdict".to_string(),
        revision: 1,
        created_at: created_at.to_string(),
        verdict: resolved.lede.verdict.verdict.clone(),
        verdict_code: resolved.lede.verdict.verdict_code.clone(),
        confidence_label: resolved.lede.verdict.confidence_label.clone(),
        dissent,
        status: "current".to_string(),
        stance_label: Some(resolved.lede.verdict.stance_label.clone()),
        move_summary: Some(resolved.lede.verdict.move_summary.clone()),
        window_label: Some(resolved.lede.verdict.window_label.clone()),
        foot_note: Some(resolved.lede.verdict.foot_note.clone()),
    }
}

fn build_dispatch_contribution(
    contribution_id: &str,
    room_id: &str,
    order: u64,
    dispatch: &terminalq_finance::ResolvedDispatch,
    created_at: &str,
    suffix: &str,
    linked_contribution_ids: Vec<String>,
) -> RebriefContribution {
    RebriefContribution {
        contribution_id: contribution_id.to_string(),
        room_id: room_id.to_string(),
        order,
        author: bot_attribution(dispatch.agent),
        kind: "dispatch".to_string(),
        title: dispatch.title.clone(),
        summary: dispatch.summary.clone(),
        body: dispatch.body.clone(),
        status: "filed".to_string(),
        stance: Some(dispatch_stance_str(dispatch.stance).to_string()),
        revision: 1,
        created_at: created_at.to_string(),
        evidence_ids: dispatch
            .sources
            .iter()
            .map(|src| suffixed_id(&src.evidence_id, suffix))
            .collect(),
        linked_contribution_ids,
        latency_ms: Some(dispatch.latency_ms),
        latency_display: Some(dispatch.latency_display.clone()),
        dissent: Some(dispatch.dissent),
        query: dispatch.query.clone(),
        in_collapsed_thread: Some(true),
        linked_briefing_artifact_id: None,
    }
}

fn build_synthesis_contribution(
    contribution_id: &str,
    room_id: &str,
    order: u64,
    resolved: &ResolvedScenario,
    created_at: &str,
    suffix: &str,
    linked_contribution_ids: Vec<String>,
) -> RebriefContribution {
    RebriefContribution {
        contribution_id: contribution_id.to_string(),
        room_id: room_id.to_string(),
        order,
        author: bot_attribution(NightWireAgent::Atlas),
        kind: "synthesis".to_string(),
        title: resolved.lede.headline.clone(),
        summary: resolved.lede.verdict.verdict.clone(),
        body: resolved.lede.body.clone(),
        status: "filed".to_string(),
        stance: Some("neutral".to_string()),
        revision: 1,
        created_at: created_at.to_string(),
        evidence_ids: resolved
            .lede
            .sources
            .iter()
            .map(|src| suffixed_id(&src.evidence_id, suffix))
            .collect(),
        linked_contribution_ids,
        latency_ms: Some(SYNTHESIS_LATENCY_MS),
        latency_display: Some(SYNTHESIS_LATENCY_DISPLAY.to_string()),
        dissent: Some(false),
        query: None,
        in_collapsed_thread: Some(false),
        linked_briefing_artifact_id: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn append_briefing_and_verdict_supersessions<F>(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    parsed: &ParsedDeskResources,
    occurred_at: &str,
    next_event_id: &mut F,
    updates: &mut Vec<UpdateResourceMutation>,
) -> Result<(), SubmissionError>
where
    F: FnMut() -> Result<EventId, SubmissionError>,
{
    for (prior_briefing, prior_entity_rev, prior_evidence) in &parsed.briefings {
        if prior_briefing.status != "current" {
            continue;
        }
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| SubmissionError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_briefing.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableDeskResource::Briefing {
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
            occurred_at,
            next_event_id()?,
        )?);
    }
    for (prior_briefing, prior_entity_rev, prior_evidence) in &parsed.legacy_briefings {
        if prior_briefing.status != "current" {
            continue;
        }
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| SubmissionError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_briefing.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state_json = json!({
            "kind": "briefing",
            "briefing": superseded,
            "evidence": prior_evidence,
        })
        .to_string();
        updates.push(build_raw_superseded_update(
            room_id,
            actor_principal_id,
            &prior_briefing.artifact_id,
            "briefing",
            next_rev,
            Some(prior_briefing.version),
            state_json,
            occurred_at,
            next_event_id()?,
        )?);
    }
    for (prior_verdict, prior_version, prior_supersedes, prior_entity_rev) in &parsed.verdicts {
        if prior_verdict.status != "current" {
            continue;
        }
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| SubmissionError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_verdict.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state = DurableDeskResource::Verdict {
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
            occurred_at,
            next_event_id()?,
        )?);
    }
    for (prior_verdict, prior_entity_rev) in &parsed.legacy_verdicts {
        if prior_verdict.status != "current" {
            continue;
        }
        let next_rev = prior_entity_rev
            .checked_next()
            .map_err(|_| SubmissionError::Persistence(MutationError::RevisionExhausted))?
            .get();
        let mut superseded = prior_verdict.clone();
        superseded.status = "superseded".to_string();
        superseded.revision = next_rev;
        let state_json = json!({
            "kind": "verdict",
            "verdict": superseded,
        })
        .to_string();
        updates.push(build_raw_superseded_update(
            room_id,
            actor_principal_id,
            &prior_verdict.artifact_id,
            "verdict",
            next_rev,
            None,
            state_json,
            occurred_at,
            next_event_id()?,
        )?);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_superseded_update(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    artifact_id: &str,
    artifact_kind: &str,
    next_entity_revision: u64,
    version: u64,
    state: &DurableDeskResource,
    occurred_at: &str,
    event_id: EventId,
) -> Result<UpdateResourceMutation, SubmissionError> {
    let state_json =
        serde_json::to_string(state).map_err(|error| SubmissionError::Script(error.to_string()))?;
    build_raw_superseded_update(
        room_id,
        actor_principal_id,
        artifact_id,
        artifact_kind,
        next_entity_revision,
        Some(version),
        state_json,
        occurred_at,
        event_id,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_raw_superseded_update(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    artifact_id: &str,
    artifact_kind: &str,
    next_entity_revision: u64,
    version: Option<u64>,
    state_json: String,
    occurred_at: &str,
    event_id: EventId,
) -> Result<UpdateResourceMutation, SubmissionError> {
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
        resource_id: ResourceId::parse(artifact_id).map_err(|_| SubmissionError::InvalidRequest)?,
        expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json,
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
    state: &DurableDeskResource,
    occurred_at: &str,
    event_id: EventId,
) -> Result<CreateResourceMutation, SubmissionError> {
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
        resource_id: ResourceId::parse(artifact_id).map_err(|_| SubmissionError::InvalidRequest)?,
        expected_room_revision: None,
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json: serde_json::to_string(state)
            .map_err(|error| SubmissionError::Script(error.to_string()))?,
        occurred_at: occurred_at.to_string(),
        events: vec![event],
    })
}

fn resolve_actor_attribution(
    stored: &AuthorizedRoomSnapshot,
    actor_principal_id: &str,
) -> PrincipalAttribution {
    if let Some(participant) = stored
        .participants()
        .iter()
        .find(|item| item.principal_id().as_str() == actor_principal_id)
    {
        return PrincipalAttribution {
            principal_id: participant.principal_id().as_str().to_string(),
            kind: participant.kind().to_string(),
            display_name: participant.display_name().to_string(),
            handle: (actor_principal_id == "prn_owner_human").then(|| "@owner".to_string()),
        };
    }
    PrincipalAttribution {
        principal_id: actor_principal_id.to_string(),
        kind: "human".to_string(),
        display_name: "Demo Owner".to_string(),
        handle: (actor_principal_id == "prn_owner_human").then(|| "@owner".to_string()),
    }
}

fn bot_attribution(agent: NightWireAgent) -> PrincipalAttribution {
    PrincipalAttribution {
        principal_id: agent.principal_id().to_string(),
        kind: "bot".to_string(),
        display_name: agent.display_name().to_string(),
        handle: Some(agent.handle().to_string()),
    }
}

fn agent_from_principal_id(principal_id: &str) -> Option<NightWireAgent> {
    NightWireAgent::ALL
        .into_iter()
        .find(|agent| agent.principal_id() == principal_id)
}

fn suffixed_id(base: &str, suffix: &str) -> String {
    format!("{base}_{suffix}")
}

fn deterministic_open_idempotency_key(room_id: &RoomId) -> Result<String, SubmissionError> {
    let digest = Sha256::digest(format!("night_wire_open\0{}", room_id.as_str()).as_bytes());
    let hex: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let key = format!("nw-open-{hex}");
    IdempotencyKey::parse(&key).map_err(|_| SubmissionError::InvalidRequest)?;
    Ok(key)
}

fn deterministic_desk_suffix(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    idempotency_key: &str,
) -> String {
    let digest = Sha256::digest(
        format!(
            "{}\0{}\0{}\0{}",
            room_id.as_str(),
            actor_principal_id.as_str(),
            DESK_SUBMIT_OPERATION,
            idempotency_key
        )
        .as_bytes(),
    );
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn deterministic_mandate_suffix(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    idempotency_key: &str,
) -> String {
    let digest = Sha256::digest(
        format!(
            "{}\0{}\0{}\0{}",
            room_id.as_str(),
            actor_principal_id.as_str(),
            MANDATE_UPDATE_OPERATION,
            idempotency_key
        )
        .as_bytes(),
    );
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn deterministic_unkeyed_mandate_suffix(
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

fn synthesize_auto_mandate_key(
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    room_revision: u64,
    next_version: u64,
    fingerprint: &RequestFingerprint,
    occurred_at: &str,
) -> Result<IdempotencyKey, MandateError> {
    let nonce = AUTO_MANDATE_NONCE.fetch_add(1, Ordering::Relaxed);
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

fn evidence_source_kind_str(kind: EvidenceSourceKind) -> &'static str {
    match kind {
        EvidenceSourceKind::Filing => "filing",
        EvidenceSourceKind::MarketData => "market_data",
        EvidenceSourceKind::Portfolio => "portfolio",
        EvidenceSourceKind::Calculation => "calculation",
        EvidenceSourceKind::Document => "document",
    }
}

fn dispatch_stance_str(stance: DispatchStance) -> &'static str {
    match stance {
        DispatchStance::Supports => "supports",
        DispatchStance::Challenges => "challenges",
        DispatchStance::Neutral => "neutral",
    }
}

fn dissent_label_str(label: DissentLabel) -> &'static str {
    match label {
        DissentLabel::Challenge => "challenge",
        DissentLabel::Objection => "objection",
    }
}

fn provenance_status_str(status: ProvenanceStatus) -> &'static str {
    match status {
        ProvenanceStatus::Ok => "ok",
        ProvenanceStatus::Flag => "flag",
        ProvenanceStatus::Warn => "warn",
    }
}

fn activity_status_str(status: ParticipantActivityStatus) -> &'static str {
    match status {
        ParticipantActivityStatus::Ready => "ready",
        ParticipantActivityStatus::Reading => "reading",
        ParticipantActivityStatus::Dissent => "dissent",
        ParticipantActivityStatus::Watching => "watching",
        ParticipantActivityStatus::AwaitingApproval => "awaiting_approval",
        ParticipantActivityStatus::Paused => "paused",
        ParticipantActivityStatus::Unavailable => "unavailable",
    }
}

fn parse_contract_room_id(value: &str) -> Result<RoomId, SubmissionError> {
    RoomId::parse(value)
        .ok()
        .filter(|id| is_contract_identifier(id.as_str()))
        .ok_or(SubmissionError::InvalidRequest)
}

fn parse_contract_principal_id(value: &str) -> Result<PrincipalId, SubmissionError> {
    PrincipalId::parse(value)
        .ok()
        .filter(|id| is_contract_identifier(id.as_str()))
        .ok_or(SubmissionError::InvalidRequest)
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

fn validate_utc_timestamp(value: &str) -> Result<(), SubmissionError> {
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
        return Err(SubmissionError::Script(
            "desk timestamp must be canonical RFC 3339 UTC ending in Z".to_string(),
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(value)
        .map_err(|_| SubmissionError::Script("desk timestamp is not valid RFC 3339".to_string()))?;
    if parsed.offset().local_minus_utc() != 0 {
        return Err(SubmissionError::Script(
            "desk timestamp must be UTC".to_string(),
        ));
    }
    Ok(())
}

fn map_mutation_error(error: MutationError) -> SubmissionError {
    match error {
        MutationError::ActorNotRoomMember => SubmissionError::ActorNotRoomMember,
        MutationError::RoomNotFound => SubmissionError::RoomNotFound,
        MutationError::IdempotencyConflict => SubmissionError::IdempotencyConflict,
        MutationError::StaleRevision { expected, actual } => SubmissionError::StaleRevision {
            expected: expected.get(),
            actual: actual.get(),
        },
        MutationError::StaleRevisionAboveRange { expected, actual } => {
            SubmissionError::StaleRevision {
                expected,
                actual: actual.get(),
            }
        }
        other => SubmissionError::Persistence(other),
    }
}

fn map_mandate_mutation_error(error: MutationError) -> MandateError {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_mentioned_principal_ids_resolves_handles_and_callsigns_uniquely() {
        assert_eq!(
            extract_mentioned_principal_ids(
                "@risk @macro, how exposed am I to AAPL? cc @vigil and @unknown"
            ),
            vec!["prn_vigil_bot".to_string(), "prn_mara_bot".to_string()]
        );
        assert!(extract_mentioned_principal_ids("no mentions here").is_empty());
    }
}
