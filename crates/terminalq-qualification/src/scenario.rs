//! Declarative qualification scenario loader, validator and executor.
//!
//! Every scenario declares explicit initial state, inputs, execution controls,
//! expected observable transitions and final durable canonical state. Repeated
//! clean executions must match independently reviewed expectations; any domain
//! disagreement or canonical mismatch fails closed.

use crate::canonical::{
    CanonicalAdapterInvocations, CanonicalApiSnapshots, CanonicalComparisonError,
    CanonicalDiffReport, CanonicalDurableEvents, CanonicalOutcome, RuntimeAdapterInvocationRecord,
    canonicalize_sse_frame, compare_canonical_outcomes,
};
use crate::fixtures::{
    COLLABORATOR_PRINCIPAL, FixedUtcClock, FixtureError, NightWireSubmissionInput,
    OUTSIDER_PRINCIPAL, OWNER_PRINCIPAL, QualificationFixture, RISK_BOT_PRINCIPAL,
    SYNTHETIC_BOOTSTRAP_VALUE, ScriptedToolBroker, SyntheticPrincipal, SyntheticRoomSeed,
    ToolCallRequest, WIRE_BOT_PRINCIPAL, canonicalize_json, validate_canonical_utc_timestamp,
    validate_offline_value,
};
use crate::harness::{
    HarnessConfig, HarnessError, SubmissionSchedule, SyntheticQualificationHarness, parse_sse_frame,
};
use axum::http::StatusCode;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::Duration;
use terminalq_api::submission::SubmissionResult;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::{Room, RoomId};
use terminalq_runtime::adapters::ScriptedAdapter;
use terminalq_runtime::clock::ScriptedClock;
use terminalq_runtime::ids::ScriptedIdentifiers;
use terminalq_runtime::synthetic::{
    ScriptedScheduler, SyntheticEventType, SyntheticJob, SyntheticPlan,
};

/// Current schema version for checked-in declarative qualification scenarios.
pub const SCENARIO_SCHEMA_VERSION: u32 = 1;

const KNOWN_SYNTHETIC_PRINCIPALS: &[SyntheticPrincipal] = &[
    OWNER_PRINCIPAL,
    COLLABORATOR_PRINCIPAL,
    OUTSIDER_PRINCIPAL,
    WIRE_BOT_PRINCIPAL,
    RISK_BOT_PRINCIPAL,
];

/// Declarative synthetic principal entry inside a scenario's initial state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioPrincipalDecl {
    pub principal_id: String,
    pub kind: String,
    pub display_name: String,
    pub role: String,
    pub owner_principal_id: Option<String>,
}

/// Declarative room seed entry inside a scenario's initial state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioRoomDecl {
    pub room_id: String,
    pub title: String,
    pub owner_principal_id: String,
    pub member_principal_ids: Vec<String>,
    pub created_at: String,
}

/// Explicit initial state materialized in isolated demo storage before inputs run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioInitialState {
    pub principals: Vec<ScenarioPrincipalDecl>,
    pub rooms: Vec<ScenarioRoomDecl>,
    pub actor_principal_id: String,
}

/// One scripted runtime job declared in a scenario's inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioRuntimeJob {
    pub key: String,
    pub event_type: String,
}

/// Scripted `SyntheticRuntime` plan declared in a scenario's inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioRuntimePlan {
    pub room_id: String,
    pub actor_principal_id: String,
    pub jobs: Vec<ScenarioRuntimeJob>,
}

/// Night Wire REST submission input declared in a scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioSubmissionInput {
    pub room_id: String,
    pub prompt: String,
    pub idempotency_key: String,
    pub expected_revision: Option<u64>,
}

/// Explicit inputs exercised during scenario execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioInputs {
    pub preference_room_id: Option<String>,
    pub runtime_plan: ScenarioRuntimePlan,
    #[serde(deserialize_with = "deserialize_strict_tool_requests")]
    pub tool_requests: Vec<ToolCallRequest>,
    pub night_wire_submission: ScenarioSubmissionInput,
}

/// Controls whether staged Night Wire submissions finalize immediately or wait
/// for explicit gate release after staged SSE progress is observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioSubmissionSchedule {
    Immediate,
    Gated,
}

impl From<ScenarioSubmissionSchedule> for SubmissionSchedule {
    fn from(value: ScenarioSubmissionSchedule) -> Self {
        match value {
            ScenarioSubmissionSchedule::Immediate => Self::Immediate,
            ScenarioSubmissionSchedule::Gated => Self::Gated,
        }
    }
}

/// Deterministic identifier streams injected into `SyntheticRuntime`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioRuntimeIdentifiers {
    pub resources: Vec<String>,
    pub events: Vec<String>,
    pub idempotency_keys: Vec<String>,
}

/// One scripted runtime adapter response bound to a job key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioAdapterResponse {
    pub job_key: String,
    pub output: Value,
}

/// One scripted offline tool response bound to a tool name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioToolResponse {
    pub tool_name: String,
    pub output: Value,
}

/// Explicit deterministic execution controls (clocks, IDs, scheduler order,
/// scripted adapter/tool responses and streaming timeouts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioExecutionControls {
    pub submission_schedule: ScenarioSubmissionSchedule,
    pub completion_order: Vec<String>,
    pub runtime_timestamps: Vec<String>,
    pub runtime_identifiers: ScenarioRuntimeIdentifiers,
    pub runtime_adapter_responses: Vec<ScenarioAdapterResponse>,
    pub tool_responses: Vec<ScenarioToolResponse>,
    pub tool_invocation_ids: Vec<String>,
    pub tool_timestamps: Vec<String>,
    pub heartbeat_timestamp: String,
    pub heartbeat_interval_ms: u64,
    pub sse_timeout_ms: u64,
}

/// One independently reviewed observable transition in room sequence order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedTransition {
    pub room_id: String,
    pub room_seq: i64,
    pub event_id: String,
    pub event_type: String,
    pub entity_id: String,
    pub entity_revision: u64,
    pub cause_kind: String,
    pub actor_principal_id: Option<String>,
    pub occurred_at: String,
}

/// Complete declarative qualification scenario document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualificationScenario {
    pub schema_version: u32,
    pub scenario_id: String,
    pub title: String,
    pub family: String,
    pub description: String,
    pub reviewed_by: String,
    pub reviewed_at: String,
    pub initial_state: ScenarioInitialState,
    pub inputs: ScenarioInputs,
    pub execution_controls: ScenarioExecutionControls,
    pub expected_transitions: Vec<ExpectedTransition>,
    pub expected_outcome: CanonicalOutcome,
}

/// Result of executing and strictly verifying a [`QualificationScenario`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioExecutionResult {
    pub scenario_id: String,
    pub outcome: CanonicalOutcome,
    pub outcome_sha256: String,
    pub transitions: Vec<ExpectedTransition>,
    pub observed_gated_staged_events: usize,
}

/// Fail-closed error returned when loading, validating or running a scenario.
#[derive(Debug)]
pub enum ScenarioError {
    Io(std::io::Error),
    Parse(String),
    InvalidScenario(String),
    FixtureDomainDisagreement(String),
    Harness(HarnessError),
    TransitionMismatch {
        index: usize,
        expected: Box<Option<ExpectedTransition>>,
        actual: Box<Option<ExpectedTransition>>,
        detail: String,
    },
    OutcomeMismatch(Box<CanonicalDiffReport>),
    CanonicalComparison(CanonicalComparisonError),
}

impl fmt::Display for ScenarioError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "scenario I/O error: {error}"),
            Self::Parse(detail) => write!(formatter, "scenario parse error: {detail}"),
            Self::InvalidScenario(detail) => write!(formatter, "invalid scenario: {detail}"),
            Self::FixtureDomainDisagreement(detail) => {
                write!(formatter, "fixture/domain rule disagreement: {detail}")
            }
            Self::Harness(error) => error.fmt(formatter),
            Self::TransitionMismatch {
                index,
                expected,
                actual,
                detail,
            } => write!(
                formatter,
                "observable transition mismatch at index {index}: {detail} (expected={expected:?}, actual={actual:?})"
            ),
            Self::OutcomeMismatch(report) => report.fmt(formatter),
            Self::CanonicalComparison(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ScenarioError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Harness(error) => Some(error),
            Self::CanonicalComparison(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ScenarioError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<HarnessError> for ScenarioError {
    fn from(error: HarnessError) -> Self {
        Self::Harness(error)
    }
}

impl From<FixtureError> for ScenarioError {
    fn from(error: FixtureError) -> Self {
        Self::InvalidScenario(error.to_string())
    }
}

impl QualificationScenario {
    /// Parses and validates a scenario from JSON text, rejecting duplicate
    /// object keys, credentials, external URLs, unknown fields and
    /// fixture/domain disagreements up front.
    pub fn from_json_str(raw: &str) -> Result<Self, ScenarioError> {
        let value = parse_strict_json_value(raw)
            .map_err(|error| ScenarioError::Parse(format!("invalid JSON: {error}")))?;
        validate_offline_value(&value)
            .map_err(|error| ScenarioError::InvalidScenario(error.to_string()))?;
        let scenario: Self = serde_json::from_value(value)
            .map_err(|error| ScenarioError::Parse(format!("invalid scenario schema: {error}")))?;
        scenario.validate()?;
        Ok(scenario)
    }

    /// Loads and validates a checked-in declarative scenario file from disk.
    pub fn load_file(path: impl AsRef<Path>) -> Result<Self, ScenarioError> {
        let raw = fs::read_to_string(path)?;
        Self::from_json_str(&raw)
    }

    /// Validates scenario metadata, execution controls, offline hygiene and
    /// domain consistency of declared initial state.
    pub fn validate(&self) -> Result<(), ScenarioError> {
        let serialized = serde_json::to_value(self).map_err(|error| {
            ScenarioError::InvalidScenario(format!("failed to serialize scenario: {error}"))
        })?;
        validate_offline_value(&serialized)
            .map_err(|error| ScenarioError::InvalidScenario(error.to_string()))?;

        if self.schema_version != SCENARIO_SCHEMA_VERSION {
            return Err(ScenarioError::InvalidScenario(format!(
                "unsupported scenario schema_version {}, expected {SCENARIO_SCHEMA_VERSION}",
                self.schema_version
            )));
        }
        for (field, value) in [
            ("scenario_id", self.scenario_id.as_str()),
            ("title", self.title.as_str()),
            ("family", self.family.as_str()),
            ("description", self.description.as_str()),
            ("reviewed_by", self.reviewed_by.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(ScenarioError::InvalidScenario(format!(
                    "scenario field {field:?} must not be empty"
                )));
            }
        }
        validate_canonical_utc_timestamp(&self.reviewed_at)
            .map_err(|error| ScenarioError::InvalidScenario(format!("reviewed_at: {error}")))?;
        validate_canonical_utc_timestamp(&self.execution_controls.heartbeat_timestamp).map_err(
            |error| ScenarioError::InvalidScenario(format!("heartbeat_timestamp: {error}")),
        )?;
        if self.execution_controls.heartbeat_interval_ms == 0 {
            return Err(ScenarioError::InvalidScenario(
                "heartbeat_interval_ms must be positive".to_owned(),
            ));
        }
        if self.execution_controls.sse_timeout_ms == 0 {
            return Err(ScenarioError::InvalidScenario(
                "sse_timeout_ms must be positive".to_owned(),
            ));
        }
        if self.expected_transitions.is_empty() {
            return Err(ScenarioError::InvalidScenario(
                "expected_transitions must not be empty".to_owned(),
            ));
        }
        for (index, transition) in self.expected_transitions.iter().enumerate() {
            if transition.room_id.trim().is_empty()
                || transition.event_id.trim().is_empty()
                || transition.event_type.trim().is_empty()
                || transition.entity_id.trim().is_empty()
                || transition.cause_kind.trim().is_empty()
                || transition.room_seq < 1
            {
                return Err(ScenarioError::InvalidScenario(format!(
                    "expected_transitions[{index}] has empty identifier or non-positive room_seq"
                )));
            }
            validate_canonical_utc_timestamp(&transition.occurred_at).map_err(|error| {
                ScenarioError::InvalidScenario(format!(
                    "expected_transitions[{index}].occurred_at: {error}"
                ))
            })?;
        }

        // Validate domain consistency of initial principals and rooms.
        let mut domain_principals = BTreeMap::new();
        for decl in &self.initial_state.principals {
            let synthetic = resolve_synthetic_principal(decl)?;
            if domain_principals.contains_key(synthetic.principal_id) {
                return Err(ScenarioError::InvalidScenario(format!(
                    "duplicate principal {:?} in initial_state",
                    synthetic.principal_id
                )));
            }
            let domain_principal = synthetic.domain_principal().map_err(|error| {
                ScenarioError::FixtureDomainDisagreement(format!(
                    "principal {:?} violates domain rules: {error}",
                    decl.principal_id
                ))
            })?;
            domain_principals.insert(synthetic.principal_id.to_owned(), domain_principal);
        }
        if !domain_principals.contains_key(&self.initial_state.actor_principal_id) {
            return Err(ScenarioError::FixtureDomainDisagreement(format!(
                "actor_principal_id {:?} is not declared in initial_state.principals",
                self.initial_state.actor_principal_id
            )));
        }

        let mut seen_rooms = BTreeSet::new();
        for room in &self.initial_state.rooms {
            if !seen_rooms.insert(room.room_id.as_str()) {
                return Err(ScenarioError::InvalidScenario(format!(
                    "duplicate room {:?} in initial_state",
                    room.room_id
                )));
            }
            validate_canonical_utc_timestamp(&room.created_at).map_err(|error| {
                ScenarioError::InvalidScenario(format!(
                    "room {:?} created_at: {error}",
                    room.room_id
                ))
            })?;
            let owner = domain_principals
                .get(&room.owner_principal_id)
                .ok_or_else(|| {
                    ScenarioError::FixtureDomainDisagreement(format!(
                        "room {:?} owner {:?} is not declared in initial_state.principals",
                        room.room_id, room.owner_principal_id
                    ))
                })?;
            let room_id = RoomId::parse(&room.room_id).map_err(|error| {
                ScenarioError::FixtureDomainDisagreement(format!(
                    "room_id {:?} violates domain identifier rules: {error}",
                    room.room_id
                ))
            })?;
            let mut members = Vec::with_capacity(room.member_principal_ids.len() + 1);
            members.push(owner.id().clone());
            for member_id in &room.member_principal_ids {
                if !domain_principals.contains_key(member_id) {
                    return Err(ScenarioError::FixtureDomainDisagreement(format!(
                        "room {:?} member {:?} is not declared in initial_state.principals",
                        room.room_id, member_id
                    )));
                }
                let parsed = PrincipalId::parse(member_id).map_err(|error| {
                    ScenarioError::FixtureDomainDisagreement(format!(
                        "member_id {:?} violates domain identifier rules: {error}",
                        member_id
                    ))
                })?;
                members.push(parsed);
            }
            Room::new(room_id, owner, members).map_err(|error| {
                ScenarioError::FixtureDomainDisagreement(format!(
                    "room {:?} violates domain Room invariant: {error}",
                    room.room_id
                ))
            })?;
        }

        self.expected_outcome
            .validate_invariants()
            .map_err(|error| {
                ScenarioError::InvalidScenario(format!("expected_outcome invalid: {error}"))
            })?;

        Ok(())
    }
}

/// Executes a declarative [`QualificationScenario`] from completely fresh
/// isolated demo storage and verifies both expected transitions and canonical
/// final durable state.
pub async fn execute_scenario(
    scenario: &QualificationScenario,
) -> Result<ScenarioExecutionResult, ScenarioError> {
    scenario.validate()?;

    let (fixture, harness_config, actor_principal) = build_fixture_and_config(scenario)?;
    let sse_timeout = harness_config.sse_timeout;
    let submission_schedule = scenario.execution_controls.submission_schedule;
    let mut tool_broker = fixture.tool_broker.clone();

    let harness = SyntheticQualificationHarness::boot(&fixture, harness_config).await?;
    let actor = harness.authenticated_client(actor_principal).await?;

    // 1. Health & migration contract check.
    let health_resp = actor.get_health().await?;
    if health_resp.status != StatusCode::OK {
        return Err(ScenarioError::Harness(HarnessError::UnexpectedStatus {
            operation: "get_health",
            status: health_resp.status,
            body: health_resp.body,
        }));
    }
    let canonical_health = canonical_health_snapshot(&health_resp.body)?;

    // 2. Authenticated session check.
    let session_resp = actor.get_session().await?;
    if session_resp.status != StatusCode::OK {
        return Err(ScenarioError::Harness(HarnessError::UnexpectedStatus {
            operation: "get_session",
            status: session_resp.status,
            body: session_resp.body,
        }));
    }
    let canonical_principal = canonical_session_snapshot(&session_resp.body)?;

    // 3. Preferences read and optional room selection update.
    let initial_prefs = actor.get_preferences().await?;
    if initial_prefs.status != StatusCode::OK {
        return Err(ScenarioError::Harness(HarnessError::UnexpectedStatus {
            operation: "get_preferences",
            status: initial_prefs.status,
            body: initial_prefs.body,
        }));
    }
    let prefs_body = if let Some(target_room_id) = scenario.inputs.preference_room_id.as_deref() {
        let initial_revision = initial_prefs.body["revision"].as_i64().ok_or_else(|| {
            ScenarioError::Harness(HarnessError::Http(
                "preferences response missing integer revision".to_owned(),
            ))
        })?;
        let updated = actor
            .put_preferences(Some(target_room_id), Some(initial_revision))
            .await?;
        if updated.status != StatusCode::OK {
            return Err(ScenarioError::Harness(HarnessError::UnexpectedStatus {
                operation: "put_preferences",
                status: updated.status,
                body: updated.body,
            }));
        }
        updated.body
    } else {
        initial_prefs.body
    };
    let canonical_preferences = canonical_preferences_snapshot(&prefs_body)?;

    // 4. Open live SSE stream on the scripted room BEFORE executing `SyntheticRuntime`.
    let scripted_room_id = fixture.synthetic_plan.room_id.clone();
    let expected_scripted_events = fixture.synthetic_plan.jobs.len();
    let mut live_scripted_sse = actor.open_sse_stream(&scripted_room_id, None).await?;
    let synthetic_run = harness
        .run_scripted_runtime(
            fixture.synthetic_plan,
            fixture.clock,
            fixture.identifiers,
            fixture.scheduler,
            fixture.adapter,
        )
        .await?;
    let scripted_room_sse = live_scripted_sse
        .collect_domain_events(expected_scripted_events, sse_timeout)
        .await?
        .iter()
        .map(canonicalize_sse_frame)
        .collect::<Vec<_>>();
    drop(live_scripted_sse);
    let scripted_room_durable = harness.durable_event_envelopes(&scripted_room_id).await?;
    let runtime_adapter_invocations = build_runtime_adapter_invocations(
        &scenario.inputs.runtime_plan.actor_principal_id,
        &synthetic_run,
    )?;

    // 5. Authorized scripted tool brokerage (enforces domain authorization and full consumption).
    let mut tool_invocations = Vec::with_capacity(fixture.tool_requests.len());
    for request in fixture.tool_requests {
        let record = harness.invoke_tool(&mut tool_broker, request).await?;
        tool_invocations.push(record);
    }
    tool_broker
        .ensure_consumed()
        .map_err(|error| ScenarioError::Harness(HarnessError::ToolBroker(error)))?;

    // 6. Night Wire REST submission (supporting both immediate and gated schedules).
    let mut observed_gated_staged_events = 0usize;
    let submission_resp = match submission_schedule {
        ScenarioSubmissionSchedule::Immediate => {
            actor
                .submit_night_wire(
                    &fixture.submission.room_id,
                    &fixture.submission.prompt,
                    &fixture.submission.idempotency_key,
                    fixture.submission.expected_revision,
                )
                .await?
        }
        ScenarioSubmissionSchedule::Gated => {
            let mut gated_sse = actor
                .open_sse_stream(&fixture.submission.room_id, None)
                .await?;
            let mut pending = actor.spawn_night_wire_submission(
                fixture.submission.room_id.clone(),
                fixture.submission.prompt.clone(),
                fixture.submission.idempotency_key.clone(),
                fixture.submission.expected_revision,
            );
            // Race the first staged SSE event against the spawned submission so
            // pre-event HTTP errors (e.g. 409 Conflict / 403 Forbidden) surface
            // immediately instead of blocking until `sse_timeout`.
            let early_response = tokio::select! {
                staged_result = gated_sse.collect_domain_events(1, sse_timeout) => {
                    match staged_result {
                        Ok(staged_frames) => {
                            let staged = staged_frames.first().ok_or_else(|| {
                                pending.abort();
                                ScenarioError::Harness(HarnessError::Sse(
                                    "gated submission observed zero staged SSE frames".to_owned(),
                                ))
                            })?;
                            let status = staged.data["payload"]["status"].as_str();
                            if staged.event != "submission.filing"
                                || !matches!(status, Some("pending" | "active" | "complete"))
                            {
                                pending.abort();
                                let _ = pending.await;
                                return Err(ScenarioError::Harness(HarnessError::Sse(format!(
                                    "expected staged submission.filing progress frame, got event={:?} status={status:?}",
                                    staged.event
                                ))));
                            }
                            observed_gated_staged_events = staged_frames.len();
                            if !harness.release_progress_gate() {
                                pending.abort();
                                let _ = pending.await;
                                return Err(ScenarioError::InvalidScenario(
                                    "gated submission schedule did not initialize a progress gate"
                                        .to_owned(),
                                ));
                            }
                            drop(gated_sse);
                            None
                        }
                        Err(error) => {
                            pending.abort();
                            let _ = pending.await;
                            return Err(error.into());
                        }
                    }
                }
                completed = &mut pending => {
                    drop(gated_sse);
                    let response = completed.map_err(|error| {
                        ScenarioError::Harness(HarnessError::Http(format!(
                            "gated submission task failed: {error}"
                        )))
                    })??;
                    Some(response)
                }
            };
            match early_response {
                Some(response) => response,
                None => pending.await.map_err(|error| {
                    ScenarioError::Harness(HarnessError::Http(format!(
                        "gated submission task failed: {error}"
                    )))
                })??,
            }
        }
    };
    if submission_resp.status != StatusCode::OK {
        return Err(ScenarioError::Harness(HarnessError::UnexpectedStatus {
            operation: "submit_night_wire",
            status: submission_resp.status,
            body: submission_resp.body,
        }));
    }
    let parsed_submission: SubmissionResult = serde_json::from_value(submission_resp.body)
        .map_err(|error| {
            ScenarioError::Harness(HarnessError::Http(format!(
                "invalid SubmissionResult: {error}"
            )))
        })?;
    let canonical_submission = canonicalize_json(
        &serde_json::to_value(&parsed_submission)
            .map_err(|error| ScenarioError::Harness(HarnessError::Http(error.to_string())))?,
    );

    let snapshot_resp = actor.get_room_snapshot(&fixture.submission.room_id).await?;
    if snapshot_resp.status != StatusCode::OK {
        return Err(ScenarioError::Harness(HarnessError::UnexpectedStatus {
            operation: "get_room_snapshot",
            status: snapshot_resp.status,
            body: snapshot_resp.body,
        }));
    }
    let night_wire_room_snapshot = canonicalize_json(&snapshot_resp.body);
    let night_wire_durable = harness
        .durable_event_envelopes(&fixture.submission.room_id)
        .await?;

    let mut night_wire_sse_stream = actor
        .open_sse_stream(&fixture.submission.room_id, None)
        .await?;
    let night_wire_sse = night_wire_sse_stream
        .collect_domain_events(night_wire_durable.len(), sse_timeout)
        .await?
        .iter()
        .map(canonicalize_sse_frame)
        .collect::<Vec<_>>();
    drop(night_wire_sse_stream);

    // 7. Deterministic SSE heartbeat frame via configured clock and cadence.
    let head_seq = match night_wire_durable.last() {
        Some(last) => last["room_seq"].as_i64().ok_or_else(|| {
            ScenarioError::Harness(HarnessError::Store(
                "last durable event missing integer room_seq".to_owned(),
            ))
        })?,
        None => 0,
    };
    let head_cursor = head_seq.to_string();
    let deterministic_sse = harness.configured_deterministic_sse_service()?;
    let actor_id = actor_principal.principal_id()?;
    let night_wire_room_id = RoomId::parse(&fixture.submission.room_id)
        .map_err(|error| ScenarioError::Harness(HarnessError::Store(error.to_string())))?;
    let mut heartbeat_stream = deterministic_sse
        .subscribe(&actor_id, &night_wire_room_id, Some(&head_cursor))
        .await
        .map_err(|error| ScenarioError::Harness(HarnessError::Sse(error.to_string())))?;
    let raw_heartbeat = tokio::time::timeout(sse_timeout, heartbeat_stream.next_frame())
        .await
        .map_err(|_| {
            ScenarioError::Harness(HarnessError::Timeout(
                "timed out waiting for deterministic heartbeat".to_owned(),
            ))
        })?
        .ok_or_else(|| {
            ScenarioError::Harness(HarnessError::Sse(
                "deterministic heartbeat stream closed unexpectedly".to_owned(),
            ))
        })?;
    drop(heartbeat_stream);
    let encoded_heartbeat = raw_heartbeat.encode();
    let trimmed_heartbeat = encoded_heartbeat.strip_suffix("\n\n").ok_or_else(|| {
        ScenarioError::Harness(HarnessError::Sse(
            "deterministic heartbeat frame missing blank-line terminator".to_owned(),
        ))
    })?;
    let night_wire_heartbeat = parse_sse_frame(trimmed_heartbeat)?
        .as_ref()
        .map(canonicalize_sse_frame)
        .ok_or_else(|| {
            ScenarioError::Harness(HarnessError::Sse(
                "deterministic heartbeat frame was empty".to_owned(),
            ))
        })?;

    let store_schema_version = harness.schema_version();
    let scripted_room_snapshot = canonicalize_json(
        &serde_json::to_value(&synthetic_run.snapshot)
            .map_err(|error| ScenarioError::Harness(HarnessError::Http(error.to_string())))?,
    );

    drop(actor);
    harness.shutdown().await?;

    let actual_outcome = CanonicalOutcome {
        store_schema_version,
        api_snapshots: CanonicalApiSnapshots {
            health: canonical_health,
            authenticated_principal: canonical_principal,
            preferences: canonical_preferences,
            night_wire_submission: canonical_submission,
            night_wire_room_snapshot,
            scripted_room_snapshot,
        },
        durable_events: CanonicalDurableEvents {
            scripted_room: scripted_room_durable,
            scripted_room_sse,
            night_wire: night_wire_durable,
            night_wire_sse,
            night_wire_heartbeat,
        },
        adapter_invocations: CanonicalAdapterInvocations {
            runtime: runtime_adapter_invocations,
            tools: tool_invocations,
        },
    }
    .canonicalized();

    let actual_transitions = extract_transitions(&actual_outcome)?;
    verify_expected_transitions(&scenario.expected_transitions, &actual_transitions)?;

    let outcome_sha256 = compare_canonical_outcomes(&scenario.expected_outcome, &actual_outcome)
        .map_err(|error| match error {
            CanonicalComparisonError::Mismatch(report) => ScenarioError::OutcomeMismatch(report),
            other => ScenarioError::CanonicalComparison(other),
        })?;

    Ok(ScenarioExecutionResult {
        scenario_id: scenario.scenario_id.clone(),
        outcome: actual_outcome,
        outcome_sha256,
        transitions: actual_transitions,
        observed_gated_staged_events,
    })
}

fn build_fixture_and_config(
    scenario: &QualificationScenario,
) -> Result<(QualificationFixture, HarnessConfig, SyntheticPrincipal), ScenarioError> {
    let mut principals = Vec::with_capacity(scenario.initial_state.principals.len());
    let mut actor_principal = None;
    for decl in &scenario.initial_state.principals {
        let resolved = resolve_synthetic_principal(decl)?;
        if resolved.principal_id == scenario.initial_state.actor_principal_id {
            actor_principal = Some(resolved);
        }
        principals.push(resolved);
    }
    let actor_principal = actor_principal.ok_or_else(|| {
        ScenarioError::FixtureDomainDisagreement(format!(
            "actor_principal_id {:?} not found in initial_state.principals",
            scenario.initial_state.actor_principal_id
        ))
    })?;

    let rooms = scenario
        .initial_state
        .rooms
        .iter()
        .map(|room| SyntheticRoomSeed {
            room_id: room.room_id.clone(),
            title: room.title.clone(),
            owner_principal_id: room.owner_principal_id.clone(),
            member_principal_ids: room.member_principal_ids.clone(),
            created_at: room.created_at.clone(),
        })
        .collect();

    let jobs = scenario
        .inputs
        .runtime_plan
        .jobs
        .iter()
        .map(|job| {
            let event_type = parse_synthetic_event_type(&job.event_type)?;
            Ok(SyntheticJob {
                key: job.key.clone(),
                event_type,
            })
        })
        .collect::<Result<Vec<_>, ScenarioError>>()?;

    let synthetic_plan = SyntheticPlan {
        room_id: scenario.inputs.runtime_plan.room_id.clone(),
        actor_principal_id: scenario.inputs.runtime_plan.actor_principal_id.clone(),
        jobs,
    };

    let controls = &scenario.execution_controls;
    let mut seen_adapter_keys = BTreeSet::new();
    for response in &controls.runtime_adapter_responses {
        if !seen_adapter_keys.insert(response.job_key.as_str()) {
            return Err(ScenarioError::InvalidScenario(format!(
                "duplicate runtime_adapter_responses job_key {:?}",
                response.job_key
            )));
        }
    }
    let adapter = ScriptedAdapter::new(
        controls
            .runtime_adapter_responses
            .iter()
            .map(|response| (response.job_key.clone(), response.output.clone())),
    );
    let clock = ScriptedClock::new(controls.runtime_timestamps.clone());
    let identifiers = ScriptedIdentifiers::new(
        controls.runtime_identifiers.resources.clone(),
        controls.runtime_identifiers.events.clone(),
        controls.runtime_identifiers.idempotency_keys.clone(),
    );
    let scheduler = ScriptedScheduler::new(controls.completion_order.clone());

    let mut seen_tool_names = BTreeSet::new();
    for response in &controls.tool_responses {
        if !seen_tool_names.insert(response.tool_name.as_str()) {
            return Err(ScenarioError::InvalidScenario(format!(
                "duplicate tool_responses tool_name {:?}",
                response.tool_name
            )));
        }
    }
    let tool_broker = ScriptedToolBroker::new(
        controls
            .tool_responses
            .iter()
            .map(|response| (response.tool_name.clone(), response.output.clone())),
        controls.tool_invocation_ids.clone(),
        controls.tool_timestamps.clone(),
    )
    .map_err(|error| ScenarioError::Harness(HarnessError::ToolBroker(error)))?;

    let heartbeat_timestamp =
        FixedUtcClock::parse_rfc3339(&controls.heartbeat_timestamp)?.timestamp();

    let submission = NightWireSubmissionInput {
        room_id: scenario.inputs.night_wire_submission.room_id.clone(),
        prompt: scenario.inputs.night_wire_submission.prompt.clone(),
        idempotency_key: scenario
            .inputs
            .night_wire_submission
            .idempotency_key
            .clone(),
        expected_revision: scenario.inputs.night_wire_submission.expected_revision,
    };

    let fixture = QualificationFixture {
        principals,
        rooms,
        synthetic_plan,
        clock,
        identifiers,
        scheduler,
        adapter,
        tool_broker,
        tool_requests: scenario.inputs.tool_requests.clone(),
        submission,
        heartbeat_timestamp,
    };

    let harness_config = HarnessConfig {
        bootstrap_secret: SYNTHETIC_BOOTSTRAP_VALUE.to_owned(),
        submission_schedule: controls.submission_schedule.into(),
        sse_timeout: Duration::from_millis(controls.sse_timeout_ms),
        heartbeat_interval: Duration::from_millis(controls.heartbeat_interval_ms),
        ..HarnessConfig::default()
    };

    Ok((fixture, harness_config, actor_principal))
}

fn resolve_synthetic_principal(
    decl: &ScenarioPrincipalDecl,
) -> Result<SyntheticPrincipal, ScenarioError> {
    let Some(known) = KNOWN_SYNTHETIC_PRINCIPALS
        .iter()
        .copied()
        .find(|candidate| candidate.principal_id == decl.principal_id)
    else {
        return Err(ScenarioError::FixtureDomainDisagreement(format!(
            "unknown synthetic principal {:?} is not registered in qualification catalog",
            decl.principal_id
        )));
    };
    if known.kind != decl.kind
        || known.display_name != decl.display_name
        || known.role != decl.role
        || known.owner_principal_id != decl.owner_principal_id.as_deref()
    {
        return Err(ScenarioError::FixtureDomainDisagreement(format!(
            "principal {:?} declaration disagrees with catalog identity (expected kind={:?}, display_name={:?}, role={:?}, owner={:?})",
            decl.principal_id, known.kind, known.display_name, known.role, known.owner_principal_id
        )));
    }
    Ok(known)
}

fn parse_synthetic_event_type(value: &str) -> Result<SyntheticEventType, ScenarioError> {
    match value {
        "submission.filing" => Ok(SyntheticEventType::SubmissionFiling),
        "contribution.created" => Ok(SyntheticEventType::ContributionCreated),
        "artifact.published" => Ok(SyntheticEventType::ArtifactPublished),
        other => Err(ScenarioError::InvalidScenario(format!(
            "unsupported runtime job event_type {other:?}"
        ))),
    }
}

fn build_runtime_adapter_invocations(
    actor_principal_id: &str,
    run: &terminalq_runtime::synthetic::SyntheticRun,
) -> Result<Vec<RuntimeAdapterInvocationRecord>, ScenarioError> {
    let resources_by_id: BTreeMap<&str, &terminalq_runtime::synthetic::SyntheticResourceSnapshot> =
        run.snapshot
            .resources
            .iter()
            .map(|resource| (resource.resource_id.as_str(), resource))
            .collect();

    let mut records = Vec::with_capacity(run.events.len());
    for (index, event) in run.events.iter().enumerate() {
        let resource_id = event
            .payload
            .get("submission_id")
            .or_else(|| event.payload.get("contribution_id"))
            .or_else(|| event.payload.get("artifact_id"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ScenarioError::InvalidScenario(format!(
                    "runtime event {:?} missing entity identifier in payload",
                    event.event_id
                ))
            })?;
        let resource = resources_by_id.get(resource_id).ok_or_else(|| {
            ScenarioError::InvalidScenario(format!(
                "runtime snapshot missing resource {resource_id:?} referenced by event {:?}",
                event.event_id
            ))
        })?;
        let job_key = resource.state["job_key"].as_str().ok_or_else(|| {
            ScenarioError::InvalidScenario(format!(
                "runtime resource {resource_id:?} missing job_key in state"
            ))
        })?;
        let output = canonicalize_json(&resource.state["output"]);
        records.push(RuntimeAdapterInvocationRecord {
            order: index + 1,
            job_key: job_key.to_owned(),
            event_type: event.event_type.clone(),
            resource_id: resource_id.to_owned(),
            event_id: event.event_id.clone(),
            room_sequence: event.room_sequence,
            entity_revision: event.entity_revision,
            actor_principal_id: actor_principal_id.to_owned(),
            occurred_at: event.occurred_at.clone(),
            output,
        });
    }
    Ok(records)
}

fn extract_transitions(
    outcome: &CanonicalOutcome,
) -> Result<Vec<ExpectedTransition>, ScenarioError> {
    let mut transitions = Vec::with_capacity(
        outcome.durable_events.scripted_room.len() + outcome.durable_events.night_wire.len(),
    );
    for event in outcome
        .durable_events
        .scripted_room
        .iter()
        .chain(outcome.durable_events.night_wire.iter())
    {
        transitions.push(transition_from_envelope(event)?);
    }
    Ok(transitions)
}

fn transition_from_envelope(event: &Value) -> Result<ExpectedTransition, ScenarioError> {
    let room_id = event["room_id"]
        .as_str()
        .ok_or_else(|| ScenarioError::InvalidScenario("event missing room_id".to_owned()))?
        .to_owned();
    let room_seq = event["room_seq"]
        .as_i64()
        .ok_or_else(|| ScenarioError::InvalidScenario("event missing room_seq".to_owned()))?;
    let event_id = event["event_id"]
        .as_str()
        .ok_or_else(|| ScenarioError::InvalidScenario("event missing event_id".to_owned()))?
        .to_owned();
    let event_type = event["event_type"]
        .as_str()
        .ok_or_else(|| ScenarioError::InvalidScenario("event missing event_type".to_owned()))?
        .to_owned();
    let entity_id = event["entity_id"]
        .as_str()
        .ok_or_else(|| ScenarioError::InvalidScenario("event missing entity_id".to_owned()))?
        .to_owned();
    let entity_revision = event["entity_revision"].as_u64().ok_or_else(|| {
        ScenarioError::InvalidScenario("event missing entity_revision".to_owned())
    })?;
    let cause_kind = event["cause"]["kind"]
        .as_str()
        .ok_or_else(|| ScenarioError::InvalidScenario("event missing cause.kind".to_owned()))?
        .to_owned();
    let actor_principal_id = event["cause"]["actor_principal_id"]
        .as_str()
        .map(str::to_owned);
    let occurred_at = event["occurred_at"]
        .as_str()
        .ok_or_else(|| ScenarioError::InvalidScenario("event missing occurred_at".to_owned()))?
        .to_owned();

    Ok(ExpectedTransition {
        room_id,
        room_seq,
        event_id,
        event_type,
        entity_id,
        entity_revision,
        cause_kind,
        actor_principal_id,
        occurred_at,
    })
}

fn verify_expected_transitions(
    expected: &[ExpectedTransition],
    actual: &[ExpectedTransition],
) -> Result<(), ScenarioError> {
    let shared = expected.len().min(actual.len());
    for index in 0..shared {
        if expected[index] != actual[index] {
            return Err(ScenarioError::TransitionMismatch {
                index,
                expected: Box::new(Some(expected[index].clone())),
                actual: Box::new(Some(actual[index].clone())),
                detail: "observed transition diverged from expected transition".to_owned(),
            });
        }
    }
    if expected.len() != actual.len() {
        return Err(ScenarioError::TransitionMismatch {
            index: shared,
            expected: Box::new(expected.get(shared).cloned()),
            actual: Box::new(actual.get(shared).cloned()),
            detail: format!(
                "transition count mismatch: expected {}, actual {}",
                expected.len(),
                actual.len()
            ),
        });
    }
    Ok(())
}

fn parse_strict_json_value(raw: &str) -> Result<Value, String> {
    struct StrictValue(Value);

    impl<'de> Deserialize<'de> for StrictValue {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: Deserializer<'de>,
        {
            struct StrictVisitor;

            impl<'de> Visitor<'de> for StrictVisitor {
                type Value = Value;

                fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                    formatter.write_str("any valid JSON value without duplicate object keys")
                }

                fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                    Ok(Value::Bool(value))
                }

                fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                    Ok(Value::from(value))
                }

                fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                    Ok(Value::from(value))
                }

                fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
                where
                    E: de::Error,
                {
                    serde_json::Number::from_f64(value)
                        .map(Value::Number)
                        .ok_or_else(|| de::Error::custom("non-finite JSON number"))
                }

                fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                    Ok(Value::String(value.to_owned()))
                }

                fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                    Ok(Value::String(value))
                }

                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }

                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Value::Null)
                }

                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: SeqAccess<'de>,
                {
                    let mut items = Vec::new();
                    while let Some(StrictValue(element)) = seq.next_element()? {
                        items.push(element);
                    }
                    Ok(Value::Array(items))
                }

                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: MapAccess<'de>,
                {
                    let mut object = Map::new();
                    while let Some((key, StrictValue(val))) =
                        map.next_entry::<String, StrictValue>()?
                    {
                        if object.contains_key(&key) {
                            return Err(de::Error::custom(format!(
                                "duplicate JSON object key {key:?}"
                            )));
                        }
                        object.insert(key, val);
                    }
                    Ok(Value::Object(object))
                }
            }

            deserializer.deserialize_any(StrictVisitor).map(StrictValue)
        }
    }

    let parsed: StrictValue = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    Ok(parsed.0)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictToolCallRequestDto {
    tool_name: String,
    room_id: String,
    actor_principal_id: String,
    resource_id: String,
    arguments: Value,
}

impl From<StrictToolCallRequestDto> for ToolCallRequest {
    fn from(dto: StrictToolCallRequestDto) -> Self {
        Self {
            tool_name: dto.tool_name,
            room_id: dto.room_id,
            actor_principal_id: dto.actor_principal_id,
            resource_id: dto.resource_id,
            arguments: dto.arguments,
        }
    }
}

fn deserialize_strict_tool_requests<'de, D>(
    deserializer: D,
) -> Result<Vec<ToolCallRequest>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<StrictToolCallRequestDto>::deserialize(deserializer)
        .map(|items| items.into_iter().map(Into::into).collect())
}

fn canonical_health_snapshot(value: &Value) -> Result<Value, ScenarioError> {
    let instance_id = value["instance_id"].as_str().ok_or_else(|| {
        ScenarioError::Harness(HarnessError::Http(
            "health report missing instance_id".to_owned(),
        ))
    })?;
    if instance_id.len() != 16 || !instance_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ScenarioError::Harness(HarnessError::Http(format!(
            "health report instance_id is malformed: {instance_id:?}"
        ))));
    }
    Ok(canonicalize_json(&json!({
        "status": value["status"],
        "mode": value["mode"],
        "app_version": value["app_version"],
        "schema_version": value["schema_version"],
        "startup_stage": value["startup_stage"],
        "synthetic": value["synthetic"],
        "live_configured": value["live_configured"],
        "domain_model_version": value["domain_model_version"],
        "store_configured": value["store_configured"],
        "synthetic_isolated": value["synthetic_isolated"],
        "remediation": value["remediation"],
    })))
}

fn canonical_session_snapshot(value: &Value) -> Result<Value, ScenarioError> {
    let session_id = value["session_id"].as_str().ok_or_else(|| {
        ScenarioError::Harness(HarnessError::Http(
            "session response missing session_id".to_owned(),
        ))
    })?;
    if !session_id.starts_with("ses_") || session_id.len() <= 4 {
        return Err(ScenarioError::Harness(HarnessError::Http(format!(
            "session response has malformed session_id: {session_id:?}"
        ))));
    }
    let issued_at = value["issued_at"].as_str().ok_or_else(|| {
        ScenarioError::Harness(HarnessError::Http(
            "session response missing issued_at".to_owned(),
        ))
    })?;
    let expires_at = value["expires_at"].as_str().ok_or_else(|| {
        ScenarioError::Harness(HarnessError::Http(
            "session response missing expires_at".to_owned(),
        ))
    })?;
    let issued_at = validate_canonical_utc_timestamp(issued_at)?;
    let expires_at = validate_canonical_utc_timestamp(expires_at)?;
    if expires_at <= issued_at {
        return Err(ScenarioError::Harness(HarnessError::Http(
            "session expires_at must be strictly after issued_at".to_owned(),
        )));
    }
    Ok(canonicalize_json(&json!({
        "principal": value["principal"],
        "mode": value["mode"],
    })))
}

fn canonical_preferences_snapshot(value: &Value) -> Result<Value, ScenarioError> {
    let updated_at = value["updated_at"].as_str().ok_or_else(|| {
        ScenarioError::Harness(HarnessError::Http(
            "preferences response missing updated_at".to_owned(),
        ))
    })?;
    validate_canonical_utc_timestamp(updated_at)?;
    Ok(canonicalize_json(&json!({
        "principal_id": value["principal_id"],
        "last_selected_room_id": value["last_selected_room_id"],
        "last_selected_status": value["last_selected_status"],
        "unavailable_notice": value["unavailable_notice"],
        "revision": value["revision"],
    })))
}
