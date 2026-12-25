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

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_finance::{
    AssetClass, CapStatusKind, Coverage, DispatchStance, DissentLabel, EvidenceSourceKind, Horizon,
    MandateConfig, NightWireAgent, ParticipantActivity, ParticipantActivityStatus, PortfolioDrift,
    ProvenanceStatus, ResolvedScenario, RiskBand, ScenarioId, SourceRef, TargetMix,
    apply_cap_policy, compute_portfolio_drift, format_signed_pts, format_tenths_pct,
    instantiate_night_wire_preset, night_wire_starters, resolve_prompt, resolve_scenario,
    value_demo_book,
};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{
    AtomicMutationStore, AuthorizedRoomSnapshot, CreateResourceMutation, MutationError, NewEvent,
    RoomResourceState, UpdateResourceMutation,
};

use crate::night_wire::{
    BriefingArtifact, DispatchSummary, DurableDissentItem, EvidenceArtifact, FilingProgress,
    FilingStep, PrincipalAttribution, RoomDescriptor, RoomSnapshot, SnapshotArtifact,
    SnapshotContribution, SnapshotCounts, SnapshotWatermark, SubmissionResult, SubmissionStatus,
    VerdictArtifact,
};
use crate::night_wire_mandate::{
    BookArtifact, BookCapStatusArtifact, BookPosition, BookTotals, FixedMandateClock,
    GeneratedRebriefBundle, LedgerArtifact, MandateArtifact, MandateCap, MandateClock,
    MandateError, MandateTarget, MandateUpdateCommand, MandateUpdateResult,
    NightWireMandateCoordinator, ProvenanceLedgerEntry, RebriefContext, RebriefContribution,
    RebriefGenerator, RebriefStatus, RebriefVerdictArtifact,
};
use crate::submission::SubmissionError;

/// Durable idempotency operation identifier for Night Wire 5-agent synthetic desk submissions.
pub const DESK_SUBMIT_OPERATION: &str = "night_wire.desk_submit";

const MAX_UNGUARDED_CAS_RETRIES: usize = 8;
const PROBE_RESOURCE_ID: &str = "sub_nw_desk_preflight";
const PROBE_EVENT_ID: &str = "evt_nw_desk_preflight.0001";
const SYNTHESIS_LATENCY_MS: u64 = 900;
const SYNTHESIS_LATENCY_DISPLAY: &str = "0.9s";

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

        let mandate_id = format!("mandate_nw_{}", ctx.id_suffix);
        let book_id = format!("book_nw_{}", ctx.id_suffix);
        let brief_id = format!("brief_nw_{}", ctx.id_suffix);
        let verdict_id = format!("verdict_nw_{}", ctx.id_suffix);
        let ledger_id = format!("ledger_nw_{}", ctx.id_suffix);

        let mandate = build_mandate_artifact_from_resolved(
            &mandate_id,
            &ctx.room_id,
            &resolved,
            &ctx.occurred_at,
        );
        let book =
            build_book_artifact_from_resolved(&book_id, &ctx.room_id, &resolved, &ctx.occurred_at);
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

    /// Returns a [`NightWireMandateCoordinator`] wired to the 3×3 scenario matrix generator
    /// for `scenario_id` and sharing this runtime's store and clock.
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
        if parsed.current_briefing().is_some() {
            return build_enriched_desk_snapshot(&stored);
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
                if refreshed_parsed.current_briefing().is_some() {
                    build_enriched_desk_snapshot(&refreshed)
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
    ///   revision checks or scenario branching.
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

            // Precedence 2: optimistic concurrency check.
            if let Some(unmatchable) = validated.unmatchable_expected_revision {
                return Err(SubmissionError::StaleRevision {
                    expected: unmatchable,
                    actual: current_room_revision,
                });
            }
            if let Some(expected) = validated.expected_revision {
                if expected.get() != current_room_revision {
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
                        Err(MutationError::StaleRevision { .. })
                            if validated.expected_revision.is_none()
                                && attempt + 1 < max_attempts =>
                        {
                            continue;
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
                        Err(MutationError::StaleRevision { .. })
                            if validated.expected_revision.is_none()
                                && attempt + 1 < max_attempts =>
                        {
                            continue;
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

    /// Updates the room's mandate using [`NightWireMandateCoordinator`] wired to the
    /// room's currently active scenario (`str_aapl_earnings`, `str_portfolio_drift`,
    /// or `str_nvda_print`).
    pub async fn update_mandate(
        &self,
        command: MandateUpdateCommand,
    ) -> Result<MandateUpdateResult, MandateError> {
        let active_scenario = self
            .active_scenario_or_default(&command.room_id, &command.actor_principal_id)
            .await;
        let coordinator = self.mandate_coordinator_for_scenario(active_scenario);
        coordinator.update_mandate(command).await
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
        build_enriched_desk_snapshot(&stored)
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

    async fn active_scenario_or_default(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> ScenarioId {
        let Ok(parsed_room) = RoomId::parse(room_id) else {
            return ScenarioId::AaplEarnings;
        };
        let Ok(parsed_actor) = PrincipalId::parse(actor_principal_id) else {
            return ScenarioId::AaplEarnings;
        };
        let Ok(resources) = self
            .store
            .authorized_room_resources(&parsed_room, &parsed_actor)
            .await
        else {
            return ScenarioId::AaplEarnings;
        };
        let Ok(parsed) = parse_desk_resources(&resources) else {
            return ScenarioId::AaplEarnings;
        };
        parsed.active_scenario()
    }

    fn validated_now(&self) -> Result<String, SubmissionError> {
        let timestamp = self.clock.now_utc();
        validate_utc_timestamp(&timestamp)?;
        Ok(timestamp)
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
                    .map(str::to_string)
            })
            .is_some_and(|kind| {
                matches!(
                    kind.as_str(),
                    "night_wire_mandate"
                        | "night_wire_book"
                        | "night_wire_briefing"
                        | "night_wire_verdict"
                        | "night_wire_ledger"
                        | "night_wire_dispatch"
                        | "night_wire_desk_submission"
                )
            })
    })
}

/// Assembles the contract-exact enriched Night Wire [`RoomSnapshot`] from one
/// consistent [`AuthorizedRoomSnapshot`] read.
pub(crate) fn build_enriched_desk_snapshot(
    stored: &AuthorizedRoomSnapshot,
) -> Result<RoomSnapshot, SubmissionError> {
    let metadata = stored.metadata();
    let parsed = parse_desk_resources(stored.resources())?;

    let active_mandate_config = parsed.active_mandate_config()?;
    let active_scenario = parsed.active_scenario();
    let current_briefing_version = parsed.current_briefing().map(|b| b.version);

    let latest_filing = parsed
        .desk_submissions
        .iter()
        .max_by_key(|sub| sub.result.revision)
        .map(|sub| (sub.result.filing.clone(), sub.result.generated_at.clone()));

    let latest_timestamp = latest_filing
        .as_ref()
        .map(|(_, ts)| ts.clone())
        .or_else(|| parsed.current_briefing().map(|b| b.created_at.clone()))
        .or_else(|| {
            parsed
                .current_mandate()
                .map(|m| m.mandate.created_at.clone())
        })
        .unwrap_or_else(|| metadata.created_at().to_string());

    // Build human participants from authorized room membership.
    let mut participants = Vec::new();
    let mut seen_principals = BTreeSet::new();
    for participant in stored.participants() {
        if seen_principals.insert(participant.principal_id().as_str().to_string()) {
            let mut value = json!({
                "principal_id": participant.principal_id().as_str(),
                "kind": participant.kind(),
                "display_name": participant.display_name(),
                "role": participant.role(),
                "specialty": null,
                "status": "active",
                "joined_at": participant.joined_at(),
            });
            if participant.principal_id().as_str() == "prn_owner_human" {
                value["handle"] = json!("@owner");
            }
            participants.push(value);
        }
    }

    // Materialize the 5-agent Night Wire room profile preset with live activity fields.
    let mut preset =
        instantiate_night_wire_preset(metadata.room_id().as_str(), metadata.created_at())
            .map_err(|error| SubmissionError::Script(error.to_string()))?;

    let live_activities = resolve_live_participant_activities(
        &parsed,
        active_scenario,
        active_mandate_config,
        current_briefing_version,
    )?;
    if let Some(activities) = live_activities {
        for update in activities {
            if let Some(bot) = preset.participant_mut(update.agent) {
                bot.set_activity(update.activity, update.activity_status)
                    .map_err(|error| SubmissionError::Script(error.to_string()))?;
            }
        }
    }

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

    // Contributions in strict ascending order.
    let mut contributions: Vec<SnapshotContribution> = parsed
        .contributions
        .into_iter()
        .map(SnapshotContribution::from)
        .collect();
    contributions.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.contribution_id.cmp(&b.contribution_id))
    });

    // Deduplicate evidence deterministically while preserving first-seen order.
    let mut seen_evidence_ids = BTreeSet::new();
    let mut evidence = Vec::new();
    for (_, _, items) in &parsed.briefings {
        for item in items {
            if seen_evidence_ids.insert(item.evidence_id.clone()) {
                evidence.push(item.clone());
            }
        }
    }

    let mut artifacts = Vec::with_capacity(
        parsed.briefings.len()
            + parsed.mandates.len()
            + parsed.books.len()
            + parsed.ledgers.len()
            + parsed.verdicts.len(),
    );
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
    let contribution_values = contributions
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| SubmissionError::Script(error.to_string()))?;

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
        filing: latest_filing.map(|(filing, _)| filing),
        generated_at: latest_timestamp,
        starters: Some(night_wire_starters()),
    })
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum DurableDeskResource {
    #[serde(rename = "night_wire_mandate")]
    Mandate {
        version: u64,
        supersedes: Option<String>,
        mandate: Box<MandateArtifact>,
        committed_result: Box<MandateUpdateResult>,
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
    mandate: MandateArtifact,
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
    legacy_max_order: u64,
}

impl ParsedDeskResources {
    fn current_mandate(&self) -> Option<&StoredMandateEntry> {
        self.mandates
            .iter()
            .rev()
            .find(|entry| entry.mandate.status == "current")
    }

    fn current_briefing(&self) -> Option<&BriefingArtifact> {
        self.briefings
            .iter()
            .rev()
            .find(|(briefing, _, _)| briefing.status == "current")
            .map(|(briefing, _, _)| briefing)
    }

    fn current_briefing_with_rev(
        &self,
    ) -> Option<&(BriefingArtifact, Revision, Vec<EvidenceArtifact>)> {
        self.briefings
            .iter()
            .rev()
            .find(|(briefing, _, _)| briefing.status == "current")
    }

    fn current_book(&self) -> Option<&(BookArtifact, u64, Option<String>, Revision)> {
        self.books
            .iter()
            .rev()
            .find(|(book, _, _, _)| book.status == "current")
    }

    fn current_verdict(&self) -> Option<&(RebriefVerdictArtifact, u64, Option<String>, Revision)> {
        self.verdicts
            .iter()
            .rev()
            .find(|(verdict, _, _, _)| verdict.status == "current")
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

    fn next_briefing_version(&self) -> Result<u64, SubmissionError> {
        self.briefings
            .iter()
            .map(|(briefing, _, _)| briefing.version)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| SubmissionError::Script("briefing version counter overflow".to_string()))
    }

    fn next_contribution_order(&self) -> Result<u64, SubmissionError> {
        let desk_max = self
            .contributions
            .iter()
            .map(|item| item.order)
            .max()
            .unwrap_or(0);
        desk_max
            .max(self.legacy_max_order)
            .checked_add(1)
            .ok_or_else(|| {
                SubmissionError::Script("contribution order counter overflow".to_string())
            })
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
        legacy_max_order: 0,
    };

    for resource in resources {
        let value: Value = serde_json::from_str(resource.state_json())
            .map_err(|error| SubmissionError::Script(error.to_string()))?;
        let Some(kind) = value.get("kind").and_then(Value::as_str) else {
            continue;
        };
        if kind == "dispatch" {
            if let Some(order) = value.pointer("/contribution/order").and_then(Value::as_u64) {
                parsed.legacy_max_order = parsed.legacy_max_order.max(order);
            }
            continue;
        }
        if !matches!(
            kind,
            "night_wire_mandate"
                | "night_wire_book"
                | "night_wire_briefing"
                | "night_wire_verdict"
                | "night_wire_ledger"
                | "night_wire_dispatch"
                | "night_wire_desk_submission"
        ) {
            continue;
        }
        let item: DurableDeskResource = serde_json::from_value(value)
            .map_err(|error| SubmissionError::Script(error.to_string()))?;
        match item {
            DurableDeskResource::Mandate {
                version, mandate, ..
            } => {
                parsed.mandates.push(StoredMandateEntry {
                    version,
                    mandate: *mandate,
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

    // Supersede prior active briefing, verdict, and ledger without deleting history.
    let mut updates = Vec::new();
    if let Some((prior_briefing, prior_entity_rev, prior_evidence)) =
        parsed.current_briefing_with_rev()
    {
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
            &validated.room_id,
            &validated.actor_principal_id,
            &prior_briefing.artifact_id,
            "briefing",
            next_rev,
            prior_briefing.version,
            &state,
            occurred_at,
            next_event_id()?,
        )?);
    }
    if let Some((prior_verdict, prior_version, prior_supersedes, prior_entity_rev)) =
        parsed.current_verdict()
    {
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
            &validated.room_id,
            &validated.actor_principal_id,
            &prior_verdict.artifact_id,
            "verdict",
            next_rev,
            *prior_version,
            &state,
            occurred_at,
            next_event_id()?,
        )?);
    }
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
        let mandate = build_mandate_artifact_from_resolved(
            &mandate_id,
            validated.room_id.as_str(),
            resolved,
            occurred_at,
        );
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
        let book = build_book_artifact_from_resolved(
            &book_id,
            validated.room_id.as_str(),
            resolved,
            occurred_at,
        );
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
        let mut author_json = json!({
            "principal_id": contribution.author.principal_id,
            "kind": contribution.author.kind,
            "display_name": contribution.author.display_name,
        });
        if let Some(handle) = contribution.author.handle.as_deref() {
            author_json["handle"] = json!(handle);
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
            occurred_at,
        )
        .map_err(map_mutation_error)?;
        let dispatch_state = DurableDeskResource::Dispatch {
            briefing_version,
            contribution: Box::new(contribution.clone()),
        };
        trailing_creates.push(CreateResourceMutation {
            actor_principal_id: validated.actor_principal_id.clone(),
            operation: format!("{DESK_SUBMIT_OPERATION}.contribution.{index}"),
            idempotency_key: validated.idempotency_key.clone(),
            request_fingerprint: fingerprint.clone(),
            room_id: validated.room_id.clone(),
            resource_id: ResourceId::parse(&contribution.contribution_id)
                .map_err(|_| SubmissionError::InvalidRequest)?,
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: serde_json::to_string(&dispatch_state)
                .map_err(|error| SubmissionError::Script(error.to_string()))?,
            occurred_at: occurred_at.to_string(),
            events: vec![contribution_event],
        });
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
        supersedes: parsed
            .current_verdict()
            .map(|(v, _, _, _)| v.artifact_id.clone()),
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

fn build_mandate_artifact_from_resolved(
    artifact_id: &str,
    room_id: &str,
    resolved: &ResolvedScenario,
    created_at: &str,
) -> MandateArtifact {
    let cap_detail = resolved
        .cap_evaluation
        .book_cap_status
        .as_ref()
        .map(|status| status.text.clone())
        .unwrap_or_else(|| "No cap-eligible holdings evaluated.".to_string());
    let cap_status = resolved
        .cap_evaluation
        .book_cap_status
        .as_ref()
        .map(|status| status.status.mandate_cap_status())
        .unwrap_or("not_evaluated");
    build_mandate_artifact_from_parts(
        artifact_id,
        room_id,
        resolved.mandate,
        created_at,
        cap_status,
        &cap_detail,
        &resolved.drift,
    )
}

fn build_mandate_artifact_from_parts(
    artifact_id: &str,
    room_id: &str,
    config: MandateConfig,
    created_at: &str,
    cap_status: &str,
    cap_detail: &str,
    drift: &PortfolioDrift,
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

fn build_book_artifact_from_resolved(
    artifact_id: &str,
    room_id: &str,
    resolved: &ResolvedScenario,
    created_at: &str,
) -> BookArtifact {
    let positions: Vec<BookPosition> = resolved
        .portfolio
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

    let cap_status = resolved
        .cap_evaluation
        .book_cap_status
        .as_ref()
        .map(|status| {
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

    BookArtifact {
        artifact_id: artifact_id.to_string(),
        room_id: room_id.to_string(),
        kind: "book".to_string(),
        revision: 1,
        created_at: created_at.to_string(),
        as_of: resolved.portfolio.as_of.clone(),
        positions,
        totals: BookTotals {
            market_value: resolved.portfolio.total_value,
            market_value_display: resolved.portfolio.total_value_display.clone(),
            position_count: resolved.portfolio.holdings.len(),
        },
        warnings: Vec::new(),
        status: "current".to_string(),
        cap_status,
        target_mix_display: Some(resolved.drift.target_mix_display.clone()),
    }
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
    }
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
        state_json: serde_json::to_string(state)
            .map_err(|error| SubmissionError::Script(error.to_string()))?,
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

/// Evaluates the default synthetic mandate summary for diagnostics or tests without
/// writing to SQLite.
pub fn preview_default_mandate_artifact(
    room_id: &str,
    config: MandateConfig,
    created_at: &str,
) -> Result<MandateArtifact, SubmissionError> {
    let mut portfolio = value_demo_book();
    let cap_eval = apply_cap_policy(&mut portfolio, config.risk_band)
        .map_err(|error| SubmissionError::Script(error.to_string()))?;
    let drift = compute_portfolio_drift(&portfolio, TargetMix::demo_default())
        .map_err(|error| SubmissionError::Script(error.to_string()))?;
    let cap_detail = cap_eval
        .book_cap_status
        .as_ref()
        .map(|status| status.text.clone())
        .unwrap_or_else(|| "No cap-eligible holdings evaluated.".to_string());
    let cap_status = cap_eval
        .book_cap_status
        .as_ref()
        .map(|status| status.status.mandate_cap_status())
        .unwrap_or("not_evaluated");
    Ok(build_mandate_artifact_from_parts(
        "mandate_nw_preview",
        room_id,
        config,
        created_at,
        cap_status,
        &cap_detail,
        &drift,
    ))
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
