use std::fmt;

use serde_json::{Value, json};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent};

use crate::fixture::{NightWireSubmissionFixture, night_wire_submission_fixture};
use crate::night_wire::{
    BriefingArtifact, DispatchSummary, DurableNightWireState, EvidenceArtifact, FilingProgress,
    NightWireSnapshot, SubmissionResult, SubmissionStatus, VerdictArtifact,
};
use crate::synthetic::SyntheticError;

pub const NIGHT_WIRE_STARTER_PROMPT: &str =
    "Review the synthetic book against the mandate and highlight dissent.";
pub const UNSUPPORTED_SCOPE_EXPLANATION: &str = "The synthetic mode supports only the deterministic Night Wire demonstration prompt. It does not provide live market or trading analysis.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionMode {
    Synthetic,
    Live,
}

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
            Self::SyntheticModeRequired => {
                formatter.write_str("Night Wire scripted submissions require synthetic mode")
            }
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

/// Executes the checked-in Night Wire script through one atomic durable batch.
/// The explicit mode binding prevents a synthetic script from writing a live store.
#[derive(Debug, Clone)]
pub struct NightWireSubmissionService {
    store: AtomicMutationStore,
    mode: SubmissionMode,
}

impl NightWireSubmissionService {
    pub fn new(store: AtomicMutationStore, mode: SubmissionMode) -> Self {
        Self { store, mode }
    }

    pub const fn starter_prompt(&self) -> &'static str {
        NIGHT_WIRE_STARTER_PROMPT
    }

    pub async fn submit(
        &self,
        command: SubmissionCommand,
    ) -> Result<SubmissionResult, SubmissionError> {
        if self.mode != SubmissionMode::Synthetic {
            return Err(SubmissionError::SyntheticModeRequired);
        }

        let fixture = night_wire_submission_fixture()?;
        let room_id =
            RoomId::parse(&command.room_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let actor_principal_id = PrincipalId::parse(&command.actor_principal_id)
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let current_revision = self
            .store
            .authorized_room_revision(&room_id, &actor_principal_id)
            .await
            .map_err(map_mutation_error)?;
        if command.room_id != fixture.room_id {
            return Err(SubmissionError::RoomMismatch);
        }
        let expected_revision = command
            .expected_revision
            .map(Revision::new)
            .transpose()
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let normalized_prompt = normalize_prompt(&command.prompt);
        let supported = fixture
            .supported_prompts
            .iter()
            .any(|candidate| normalize_prompt(candidate) == normalized_prompt);
        if !supported {
            if let Some(expected) = expected_revision {
                if expected != current_revision {
                    return Err(SubmissionError::StaleRevision {
                        expected: expected.get(),
                        actual: current_revision.get(),
                    });
                }
            }
            return Ok(unsupported_result(&fixture, current_revision));
        }

        let idempotency_key = IdempotencyKey::parse(&command.idempotency_key)
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let fingerprint = serde_json::to_vec(&json!({
            "room_id": command.room_id,
            "prompt": normalized_prompt,
            "expected_revision": command.expected_revision,
        }))
        .map_err(|error| SubmissionError::Script(error.to_string()))?;
        let fingerprint = RequestFingerprint::from_bytes(fingerprint);
        let mut requests = Vec::with_capacity(fixture.resources.len());
        for (index, resource) in fixture.resources.iter().enumerate() {
            let resource_id = ResourceId::parse(&resource.resource_id)
                .map_err(|_| SubmissionError::InvalidRequest)?;
            let mut events = Vec::with_capacity(resource.events.len());
            for event in &resource.events {
                let event_id =
                    EventId::parse(&event.event_id).map_err(|_| SubmissionError::InvalidRequest)?;
                events.push(
                    NewEvent::new(
                        event_id,
                        &event.event_type,
                        event.payload.to_string(),
                        &event.occurred_at,
                    )
                    .map_err(map_mutation_error)?,
                );
            }
            requests.push(CreateResourceMutation {
                actor_principal_id: actor_principal_id.clone(),
                operation: resource.operation.clone(),
                idempotency_key: idempotency_key.clone(),
                request_fingerprint: fingerprint.clone(),
                room_id: room_id.clone(),
                resource_id,
                expected_room_revision: (index == 0).then_some(expected_revision).flatten(),
                state_json: resource.state.to_string(),
                occurred_at: fixture.capture_timestamp.clone(),
                events,
            });
        }
        self.store
            .create_resources_atomically(requests)
            .await
            .map_err(map_mutation_error)?;
        self.snapshot(&command.room_id, &command.actor_principal_id)
            .await
            .map(|snapshot| snapshot.result)
    }

    /// Reconstructs the complete Night Wire state exclusively from durable resources.
    pub async fn snapshot(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<NightWireSnapshot, SubmissionError> {
        if self.mode != SubmissionMode::Synthetic {
            return Err(SubmissionError::SyntheticModeRequired);
        }
        let room_id = RoomId::parse(room_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let actor_principal_id =
            PrincipalId::parse(actor_principal_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let resources = self
            .store
            .authorized_room_resources(&room_id, &actor_principal_id)
            .await
            .map_err(map_mutation_error)?;

        let mut result: Option<SubmissionResult> = None;
        let mut persisted_dispatch: Option<(DispatchSummary, Vec<String>)> = None;
        let mut briefing: Option<BriefingArtifact> = None;
        let mut evidence: Option<Vec<EvidenceArtifact>> = None;
        let mut verdict: Option<VerdictArtifact> = None;
        for resource in resources {
            let value: Value = serde_json::from_str(resource.state_json())
                .map_err(|error| SubmissionError::Script(error.to_string()))?;
            let Some(kind) = value.get("kind").and_then(Value::as_str) else {
                continue;
            };
            if !matches!(kind, "submission" | "dispatch" | "briefing" | "verdict") {
                continue;
            }
            let state: DurableNightWireState = serde_json::from_value(value)
                .map_err(|error| SubmissionError::Script(error.to_string()))?;
            match state {
                DurableNightWireState::Submission { result: value } => {
                    set_once(&mut result, value)?;
                }
                DurableNightWireState::Dispatch {
                    dispatch,
                    evidence_ids,
                } => set_once(&mut persisted_dispatch, (dispatch, evidence_ids))?,
                DurableNightWireState::Briefing {
                    briefing: value,
                    evidence: items,
                } => {
                    set_once(&mut briefing, value)?;
                    set_once(&mut evidence, items)?;
                }
                DurableNightWireState::Verdict { verdict: value } => {
                    set_once(&mut verdict, value)?;
                }
            }
        }
        let snapshot = NightWireSnapshot {
            result: result.ok_or(SubmissionError::SnapshotNotFound)?,
            briefing: briefing.ok_or(SubmissionError::SnapshotNotFound)?,
            verdict: verdict.ok_or(SubmissionError::SnapshotNotFound)?,
            evidence: evidence.ok_or(SubmissionError::SnapshotNotFound)?,
        };
        let (dispatch, dispatch_evidence_ids) =
            persisted_dispatch.ok_or(SubmissionError::SnapshotNotFound)?;
        validate_snapshot(&snapshot, &dispatch, &dispatch_evidence_ids)?;
        Ok(snapshot)
    }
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
    revision: Revision,
) -> SubmissionResult {
    let submission_id = "sub_unsupported_001".to_string();
    let explanation = UNSUPPORTED_SCOPE_EXPLANATION.to_string();
    SubmissionResult {
        submission_id: submission_id.clone(),
        room_id: fixture.room_id.clone(),
        status: SubmissionStatus::Unsupported,
        scope_explanation: Some(explanation.clone()),
        revision: revision.get(),
        filing: FilingProgress {
            submission_id,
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
    dispatch: &DispatchSummary,
    dispatch_evidence_ids: &[String],
) -> Result<(), SubmissionError> {
    let result_dispatches = &snapshot.result.dispatches;
    let evidence_ids = snapshot
        .evidence
        .iter()
        .map(|item| item.evidence_id.as_str())
        .collect::<Vec<_>>();
    let contribution_ids = result_dispatches
        .iter()
        .map(|item| item.contribution_id.as_str())
        .collect::<Vec<_>>();
    let valid = result_dispatches == std::slice::from_ref(dispatch)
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
        && dispatch_evidence_ids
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
