use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt;
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent};

use crate::fixture::{NightWireSubmissionFixture, night_wire_submission_fixture};
use crate::night_wire::{
    DispatchSummary, DurableNightWireState, FilingProgress, NightWireSnapshot, SubmissionResult,
    SubmissionStatus,
};
use crate::synthetic::SyntheticError;

pub const NIGHT_WIRE_STARTER_PROMPT: &str =
    "Review the synthetic book against the mandate and highlight dissent.";
pub const UNSUPPORTED_SCOPE_EXPLANATION: &str = "The synthetic mode supports only the deterministic Night Wire demonstration prompt. It does not provide live market or trading analysis.";
const SUBMIT_OPERATION: &str = "night_wire.submit";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionCommand {
    pub room_id: String,
    pub actor_principal_id: String,
    pub prompt: String,
    pub idempotency_key: String,
    pub expected_revision: Option<u64>,
}

#[derive(Debug)]
pub enum SubmissionError {
    SyntheticModeRequired,
    InvalidRequest,
    RoomMismatch,
    ActorNotRoomMember,
    RoomNotFound,
    IdempotencyConflict,
    StaleRevision { expected: u64, actual: u64 },
    SnapshotNotFound,
    Script(String),
    Persistence(MutationError),
}

impl fmt::Display for SubmissionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SyntheticModeRequired => formatter
                .write_str("Night Wire scripted submissions require a configured synthetic store"),
            Self::InvalidRequest => formatter.write_str("submission identifiers are invalid"),
            Self::RoomMismatch => formatter.write_str("submission room is not the scripted room"),
            Self::ActorNotRoomMember => formatter.write_str("actor is not a room member"),
            Self::RoomNotFound => formatter.write_str("room does not exist"),
            Self::IdempotencyConflict => {
                formatter.write_str("idempotency key was reused for different input")
            }
            Self::StaleRevision { expected, actual } => {
                write!(
                    formatter,
                    "stale room revision: expected {expected}, actual {actual}"
                )
            }
            Self::SnapshotNotFound => {
                formatter.write_str("the durable Night Wire snapshot is incomplete")
            }
            Self::Script(message) => formatter.write_str(message),
            Self::Persistence(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for SubmissionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Persistence(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SyntheticError> for SubmissionError {
    fn from(error: SyntheticError) -> Self {
        match error {
            SyntheticError::Script(message) => Self::Script(message),
            SyntheticError::Persistence(error) => map_mutation_error(error),
        }
    }
}

/// Opaque capability for the synthetic mode's configured store path.
///
/// The capability cannot be formed from a `live/store.sqlite3` path, so callers
/// cannot pair an arbitrary store with a caller-asserted submission mode.
#[derive(Debug, Clone)]
pub struct SyntheticSubmissionStore {
    store: AtomicMutationStore,
}

impl SyntheticSubmissionStore {
    pub fn from_configured_path(path: impl AsRef<Path>) -> Result<Self, SubmissionError> {
        let path = path.as_ref();
        let is_synthetic_store = path.file_name() == Some(OsStr::new("store.sqlite3"))
            && path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|component| component == OsStr::new("synthetic"));
        if !is_synthetic_store {
            return Err(SubmissionError::SyntheticModeRequired);
        }
        Ok(Self {
            store: AtomicMutationStore::connect_lazy(path),
        })
    }
}

/// Executes the checked-in Night Wire script through one atomic durable batch.
#[derive(Debug, Clone)]
pub struct NightWireSubmissionService {
    store: AtomicMutationStore,
}

impl NightWireSubmissionService {
    pub fn new(store: SyntheticSubmissionStore) -> Self {
        Self { store: store.store }
    }

    pub const fn starter_prompt(&self) -> &'static str {
        NIGHT_WIRE_STARTER_PROMPT
    }

    pub async fn submit(
        &self,
        command: SubmissionCommand,
    ) -> Result<SubmissionResult, SubmissionError> {
        let fixture = night_wire_submission_fixture()?;
        let room_id =
            RoomId::parse(&command.room_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let actor_principal_id = PrincipalId::parse(&command.actor_principal_id)
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let idempotency_key = IdempotencyKey::parse(&command.idempotency_key)
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let expected_revision = command
            .expected_revision
            .map(Revision::new)
            .transpose()
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let current_revision = self
            .store
            .authorized_room_revision(&room_id, &actor_principal_id)
            .await
            .map_err(map_mutation_error)?;
        if command.room_id != fixture.room_id {
            return Err(SubmissionError::RoomMismatch);
        }

        let normalized_prompt = normalize_prompt(&command.prompt);
        let fingerprint = request_fingerprint(&command, &normalized_prompt)?;
        let identifiers = SubmissionIdentifiers::new(
            &command.room_id,
            &command.actor_principal_id,
            &command.idempotency_key,
        );
        let supported = fixture
            .supported_prompts
            .iter()
            .any(|candidate| normalize_prompt(candidate) == normalized_prompt);
        let resource_count = if supported {
            fixture.resources.len()
        } else {
            1
        };
        let final_revision = checked_final_revision(current_revision, resource_count)?;
        let compare_revision = expected_revision.unwrap_or(current_revision);
        let requests = if supported {
            supported_requests(
                &fixture,
                &identifiers,
                &room_id,
                &actor_principal_id,
                &idempotency_key,
                &fingerprint,
                compare_revision,
                final_revision,
            )?
        } else {
            vec![unsupported_request(
                &fixture,
                &identifiers,
                &room_id,
                &actor_principal_id,
                &idempotency_key,
                &fingerprint,
                compare_revision,
                final_revision,
            )?]
        };
        let outcomes = self
            .store
            .create_resources_atomically(requests)
            .await
            .map_err(map_mutation_error)?;
        let committed_revision = outcomes
            .iter()
            .map(|outcome| outcome.receipt().room_revision())
            .max()
            .ok_or_else(|| {
                SubmissionError::Script("submission batch had no receipt".to_string())
            })?;
        let result = self
            .submission_result(
                &command.room_id,
                &command.actor_principal_id,
                &identifiers.submission_id,
            )
            .await?;
        if result.revision != committed_revision.get() {
            return Err(SubmissionError::Script(
                "persisted submission revision does not match its final batch receipt".to_string(),
            ));
        }
        Ok(result)
    }

    /// Reconstructs the newest complete filed Night Wire snapshot from durable resources.
    pub async fn snapshot(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<NightWireSnapshot, SubmissionError> {
        let results = self.submission_results(room_id, actor_principal_id).await?;
        let submission_id = results
            .iter()
            .filter(|result| result.status == SubmissionStatus::Filed)
            .max_by_key(|result| result.revision)
            .map(|result| result.submission_id.clone())
            .ok_or(SubmissionError::SnapshotNotFound)?;
        self.snapshot_for_submission(room_id, actor_principal_id, &submission_id)
            .await
    }

    /// Reconstructs one filed submission and all of its linked durable evidence.
    pub async fn snapshot_for_submission(
        &self,
        room_id: &str,
        actor_principal_id: &str,
        submission_id: &str,
    ) -> Result<NightWireSnapshot, SubmissionError> {
        let states = self.durable_states(room_id, actor_principal_id).await?;
        let result = states
            .iter()
            .find_map(|state| match state {
                DurableNightWireState::Submission { result }
                    if result.submission_id == submission_id =>
                {
                    Some(result.clone())
                }
                _ => None,
            })
            .ok_or(SubmissionError::SnapshotNotFound)?;
        if result.status != SubmissionStatus::Filed {
            return Err(SubmissionError::SnapshotNotFound);
        }
        let contribution_ids = result
            .dispatches
            .iter()
            .map(|dispatch| dispatch.contribution_id.as_str())
            .collect::<BTreeSet<_>>();
        let artifact_ids = result
            .artifact_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();

        let mut persisted_dispatches = Vec::new();
        let mut briefing = None;
        let mut evidence = None;
        let mut verdict = None;
        for state in states {
            match state {
                DurableNightWireState::Dispatch {
                    dispatch,
                    evidence_ids,
                } if contribution_ids.contains(dispatch.contribution_id.as_str()) => {
                    persisted_dispatches.push((dispatch, evidence_ids));
                }
                DurableNightWireState::Briefing {
                    briefing: value,
                    evidence: items,
                } if artifact_ids.contains(value.artifact_id.as_str()) => {
                    set_once(&mut briefing, value)?;
                    set_once(&mut evidence, items)?;
                }
                DurableNightWireState::Verdict { verdict: value }
                    if artifact_ids.contains(value.artifact_id.as_str()) =>
                {
                    set_once(&mut verdict, value)?;
                }
                _ => {}
            }
        }
        let snapshot = NightWireSnapshot {
            result,
            briefing: briefing.ok_or(SubmissionError::SnapshotNotFound)?,
            verdict: verdict.ok_or(SubmissionError::SnapshotNotFound)?,
            evidence: evidence.ok_or(SubmissionError::SnapshotNotFound)?,
        };
        validate_snapshot(&snapshot, &persisted_dispatches)?;
        Ok(snapshot)
    }

    async fn submission_result(
        &self,
        room_id: &str,
        actor_principal_id: &str,
        submission_id: &str,
    ) -> Result<SubmissionResult, SubmissionError> {
        self.submission_results(room_id, actor_principal_id)
            .await?
            .into_iter()
            .find(|result| result.submission_id == submission_id)
            .ok_or(SubmissionError::SnapshotNotFound)
    }

    async fn submission_results(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<Vec<SubmissionResult>, SubmissionError> {
        Ok(self
            .durable_states(room_id, actor_principal_id)
            .await?
            .into_iter()
            .filter_map(|state| match state {
                DurableNightWireState::Submission { result } => Some(result),
                _ => None,
            })
            .collect())
    }

    async fn durable_states(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<Vec<DurableNightWireState>, SubmissionError> {
        let room_id = RoomId::parse(room_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let actor_principal_id =
            PrincipalId::parse(actor_principal_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let resources = self
            .store
            .authorized_room_resources(&room_id, &actor_principal_id)
            .await
            .map_err(map_mutation_error)?;
        let mut states = Vec::new();
        for resource in resources {
            let value: Value = serde_json::from_str(resource.state_json())
                .map_err(|error| SubmissionError::Script(error.to_string()))?;
            let Some(kind) = value.get("kind").and_then(Value::as_str) else {
                continue;
            };
            if !matches!(kind, "submission" | "dispatch" | "briefing" | "verdict") {
                continue;
            }
            states.push(
                serde_json::from_value(value)
                    .map_err(|error| SubmissionError::Script(error.to_string()))?,
            );
        }
        Ok(states)
    }
}

#[derive(Debug)]
struct SubmissionIdentifiers {
    suffix: String,
    submission_id: String,
    contribution_id: String,
    briefing_id: String,
    verdict_id: String,
    evidence_id: String,
    dissent_id: String,
}

impl SubmissionIdentifiers {
    fn new(room_id: &str, actor_principal_id: &str, idempotency_key: &str) -> Self {
        let digest = Sha256::digest(
            format!("{room_id}\0{actor_principal_id}\0{idempotency_key}").as_bytes(),
        );
        let suffix = digest[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        Self {
            submission_id: format!("sub_{suffix}"),
            contribution_id: format!("ctb_{suffix}"),
            briefing_id: format!("brief_{suffix}"),
            verdict_id: format!("verdict_{suffix}"),
            evidence_id: format!("evd_{suffix}"),
            dissent_id: format!("dissent_{suffix}"),
            suffix,
        }
    }

    fn event_id(&self, index: usize) -> String {
        format!("evt_{}.{index:04}", self.suffix)
    }

    fn step_id(&self, name: &str) -> String {
        format!("step_{name}_{}", self.suffix)
    }

    fn resource_id(&self, index: usize) -> Option<&str> {
        match index {
            0 => Some(&self.submission_id),
            1 => Some(&self.contribution_id),
            2 => Some(&self.briefing_id),
            3 => Some(&self.verdict_id),
            _ => None,
        }
    }

    fn replace_string(&self, value: &str) -> Option<String> {
        match value {
            "sub_demo_001" => Some(self.submission_id.clone()),
            "ctb_0002" => Some(self.contribution_id.clone()),
            "brief_0001" => Some(self.briefing_id.clone()),
            "verdict_0001" => Some(self.verdict_id.clone()),
            "evd_synthetic_filing_001" => Some(self.evidence_id.clone()),
            "dissent_synthetic_001" => Some(self.dissent_id.clone()),
            "step_route_001" => Some(self.step_id("route")),
            "step_evidence_001" => Some(self.step_id("evidence")),
            "step_publish_001" => Some(self.step_id("publish")),
            _ => None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn supported_requests(
    fixture: &NightWireSubmissionFixture,
    identifiers: &SubmissionIdentifiers,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    idempotency_key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    compare_revision: Revision,
    final_revision: Revision,
) -> Result<Vec<CreateResourceMutation>, SubmissionError> {
    let mut requests = Vec::with_capacity(fixture.resources.len());
    let mut event_index = 0;
    for (resource_index, resource) in fixture.resources.iter().enumerate() {
        let resource_id = identifiers.resource_id(resource_index).ok_or_else(|| {
            SubmissionError::Script("unsupported fixture resource count".to_string())
        })?;
        let resource_id =
            ResourceId::parse(resource_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let mut state = resource.state.clone();
        replace_identifiers(&mut state, identifiers);
        if resource_index == 0 {
            state
                .pointer_mut("/result/revision")
                .ok_or_else(|| {
                    SubmissionError::Script(
                        "submission fixture is missing result revision".to_string(),
                    )
                })?
                .clone_from(&json!(final_revision.get()));
        }
        let mut events = Vec::with_capacity(resource.events.len());
        for event in &resource.events {
            event_index += 1;
            let event_id = EventId::parse(identifiers.event_id(event_index))
                .map_err(|_| SubmissionError::InvalidRequest)?;
            let mut payload = event.payload.clone();
            replace_identifiers(&mut payload, identifiers);
            events.push(
                NewEvent::new(
                    event_id,
                    &event.event_type,
                    payload.to_string(),
                    &event.occurred_at,
                )
                .map_err(map_mutation_error)?,
            );
        }
        requests.push(CreateResourceMutation {
            actor_principal_id: actor_principal_id.clone(),
            operation: if resource_index == 0 {
                SUBMIT_OPERATION.to_string()
            } else {
                resource.operation.clone()
            },
            idempotency_key: idempotency_key.clone(),
            request_fingerprint: fingerprint.clone(),
            room_id: room_id.clone(),
            resource_id,
            expected_room_revision: (resource_index == 0).then_some(compare_revision),
            state_json: state.to_string(),
            occurred_at: fixture.capture_timestamp.clone(),
            events,
        });
    }
    Ok(requests)
}

#[allow(clippy::too_many_arguments)]
fn unsupported_request(
    fixture: &NightWireSubmissionFixture,
    identifiers: &SubmissionIdentifiers,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    idempotency_key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    compare_revision: Revision,
    final_revision: Revision,
) -> Result<CreateResourceMutation, SubmissionError> {
    let result = unsupported_result(fixture, identifiers, final_revision);
    let state = json!({"kind": "submission", "result": result});
    let event = NewEvent::new(
        EventId::parse(identifiers.event_id(1)).map_err(|_| SubmissionError::InvalidRequest)?,
        "submission.filing",
        json!({
            "submission_id": identifiers.submission_id,
            "step_id": identifiers.step_id("scope"),
            "label": "Unsupported synthetic prompt",
            "status": "skipped",
        })
        .to_string(),
        &fixture.capture_timestamp,
    )
    .map_err(map_mutation_error)?;
    Ok(CreateResourceMutation {
        actor_principal_id: actor_principal_id.clone(),
        operation: SUBMIT_OPERATION.to_string(),
        idempotency_key: idempotency_key.clone(),
        request_fingerprint: fingerprint.clone(),
        room_id: room_id.clone(),
        resource_id: ResourceId::parse(&identifiers.submission_id)
            .map_err(|_| SubmissionError::InvalidRequest)?,
        expected_room_revision: Some(compare_revision),
        state_json: state.to_string(),
        occurred_at: fixture.capture_timestamp.clone(),
        events: vec![event],
    })
}

fn replace_identifiers(value: &mut Value, identifiers: &SubmissionIdentifiers) {
    match value {
        Value::String(text) => {
            if let Some(replacement) = identifiers.replace_string(text) {
                *text = replacement;
            }
        }
        Value::Array(items) => {
            for item in items {
                replace_identifiers(item, identifiers);
            }
        }
        Value::Object(object) => {
            for child in object.values_mut() {
                replace_identifiers(child, identifiers);
            }
        }
        _ => {}
    }
}

fn request_fingerprint(
    command: &SubmissionCommand,
    normalized_prompt: &str,
) -> Result<RequestFingerprint, SubmissionError> {
    let fingerprint = serde_json::to_vec(&json!({
        "room_id": command.room_id,
        "prompt": normalized_prompt,
        "expected_revision": command.expected_revision,
    }))
    .map_err(|error| SubmissionError::Script(error.to_string()))?;
    Ok(RequestFingerprint::from_bytes(fingerprint))
}

fn checked_final_revision(
    current_revision: Revision,
    resource_count: usize,
) -> Result<Revision, SubmissionError> {
    let increment = u64::try_from(resource_count).map_err(|_| SubmissionError::InvalidRequest)?;
    current_revision
        .get()
        .checked_add(increment)
        .and_then(|value| Revision::new(value).ok())
        .ok_or(SubmissionError::InvalidRequest)
}

fn normalize_prompt(prompt: &str) -> String {
    prompt
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn unsupported_result(
    fixture: &NightWireSubmissionFixture,
    identifiers: &SubmissionIdentifiers,
    revision: Revision,
) -> SubmissionResult {
    let explanation = UNSUPPORTED_SCOPE_EXPLANATION.to_string();
    SubmissionResult {
        submission_id: identifiers.submission_id.clone(),
        room_id: fixture.room_id.clone(),
        status: SubmissionStatus::Unsupported,
        scope_explanation: Some(explanation.clone()),
        revision: revision.get(),
        filing: FilingProgress {
            submission_id: identifiers.submission_id.clone(),
            room_id: fixture.room_id.clone(),
            status: SubmissionStatus::Unsupported,
            steps: Vec::new(),
            started_at: fixture.capture_timestamp.clone(),
            completed_at: None,
            scope_explanation: Some(explanation),
        },
        dispatches: Vec::new(),
        artifact_ids: Vec::new(),
        lede: None,
        generated_at: fixture.capture_timestamp.clone(),
    }
}

fn validate_snapshot(
    snapshot: &NightWireSnapshot,
    persisted_dispatches: &[(DispatchSummary, Vec<String>)],
) -> Result<(), SubmissionError> {
    let evidence_ids = snapshot
        .evidence
        .iter()
        .map(|item| item.evidence_id.as_str())
        .collect::<Vec<_>>();
    let contribution_ids = snapshot
        .result
        .dispatches
        .iter()
        .map(|item| item.contribution_id.as_str())
        .collect::<Vec<_>>();
    let persisted = persisted_dispatches
        .iter()
        .map(|(dispatch, _)| dispatch)
        .collect::<Vec<_>>();
    let valid = persisted == snapshot.result.dispatches.iter().collect::<Vec<_>>()
        && persisted_dispatches
            .iter()
            .all(|(_, ids)| ids.iter().map(String::as_str).collect::<Vec<_>>() == evidence_ids)
        && snapshot.result.lede.as_deref() == Some(snapshot.briefing.lede.as_str())
        && snapshot
            .briefing
            .contribution_ids
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            == contribution_ids
        && snapshot
            .briefing
            .evidence_ids
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            == evidence_ids
        && snapshot.verdict.dissent.iter().all(|item| {
            item.linked_contribution_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                == contribution_ids
                && item
                    .evidence_ids
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    == evidence_ids
        });
    if valid {
        Ok(())
    } else {
        Err(SubmissionError::Script(
            "durable Night Wire evidence links are inconsistent".to_string(),
        ))
    }
}

fn set_once<T>(slot: &mut Option<T>, value: T) -> Result<(), SubmissionError> {
    if slot.replace(value).is_some() {
        Err(SubmissionError::Script(
            "durable Night Wire snapshot contains duplicate components".to_string(),
        ))
    } else {
        Ok(())
    }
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
        other => SubmissionError::Persistence(other),
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_prompt;

    #[test]
    fn prompt_normalization_is_limited_to_case_and_whitespace() {
        assert_eq!(
            normalize_prompt("  REVIEW the synthetic book  "),
            "review the synthetic book"
        );
        assert_ne!(
            normalize_prompt("Review the live book"),
            normalize_prompt("Review the synthetic book")
        );
    }
}
