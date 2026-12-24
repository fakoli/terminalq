use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, CreateResourceOutcome, DurableEvent,
    MutationError, NewEvent,
};

use crate::adapters::ScriptedAdapter;
use crate::clock::ScriptedClock;
use crate::ids::ScriptedIdentifiers;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum SyntheticEventType {
    #[serde(rename = "submission.filing")]
    SubmissionFiling,
    #[serde(rename = "contribution.created")]
    ContributionCreated,
    #[serde(rename = "artifact.published")]
    ArtifactPublished,
}

impl SyntheticEventType {
    const fn as_str(self) -> &'static str {
        match self {
            Self::SubmissionFiling => "submission.filing",
            Self::ContributionCreated => "contribution.created",
            Self::ArtifactPublished => "artifact.published",
        }
    }

    const fn entity_field(self) -> &'static str {
        match self {
            Self::SubmissionFiling => "submission_id",
            Self::ContributionCreated => "contribution_id",
            Self::ArtifactPublished => "artifact_id",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyntheticJob {
    pub key: String,
    pub event_type: SyntheticEventType,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyntheticPlan {
    pub room_id: String,
    pub actor_principal_id: String,
    pub jobs: Vec<SyntheticJob>,
}

/// Injected completion order for jobs that could otherwise finish in a
/// nondeterministic order under asynchronous scheduling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedScheduler {
    completion_order: Vec<String>,
}

impl ScriptedScheduler {
    pub fn new(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            completion_order: values.into_iter().map(Into::into).collect(),
        }
    }

    fn ordered_jobs<'a>(
        &self,
        plan: &'a SyntheticPlan,
    ) -> Result<Vec<&'a SyntheticJob>, SyntheticError> {
        let jobs: BTreeMap<&str, &SyntheticJob> = plan
            .jobs
            .iter()
            .map(|job| (job.key.as_str(), job))
            .collect();
        if jobs.len() != plan.jobs.len() {
            return Err(SyntheticError::Script(
                "synthetic plan contains duplicate job keys".to_string(),
            ));
        }
        let scheduled: BTreeSet<&str> = self.completion_order.iter().map(String::as_str).collect();
        if scheduled.len() != self.completion_order.len() {
            return Err(SyntheticError::Script(
                "scripted scheduler contains duplicate job keys".to_string(),
            ));
        }
        let planned: BTreeSet<&str> = jobs.keys().copied().collect();
        if scheduled != planned {
            return Err(SyntheticError::Script(
                "scripted scheduler must contain every planned job exactly once".to_string(),
            ));
        }
        self.completion_order
            .iter()
            .map(|key| {
                jobs.get(key.as_str()).copied().ok_or_else(|| {
                    SyntheticError::Script(format!("scheduled job {key:?} is not planned"))
                })
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyntheticResourceSnapshot {
    pub resource_id: String,
    pub revision: u64,
    pub state: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyntheticSnapshot {
    pub room_id: String,
    pub revision: u64,
    pub watermark: i64,
    pub captured_at: String,
    pub resources: Vec<SyntheticResourceSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyntheticEvent {
    pub event_id: String,
    pub room_sequence: i64,
    pub entity_revision: u64,
    pub event_type: String,
    pub occurred_at: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyntheticRun {
    pub snapshot: SyntheticSnapshot,
    pub events: Vec<SyntheticEvent>,
}

#[derive(Debug)]
pub enum SyntheticError {
    Script(String),
    Persistence(MutationError),
}

impl fmt::Display for SyntheticError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Script(message) => formatter.write_str(message),
            Self::Persistence(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for SyntheticError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Persistence(error) => Some(error),
            Self::Script(_) => None,
        }
    }
}

impl From<MutationError> for SyntheticError {
    fn from(error: MutationError) -> Self {
        Self::Persistence(error)
    }
}

struct PreparedMutation {
    job_key: String,
    event_type: SyntheticEventType,
    resource_id: ResourceId,
    idempotency_key: IdempotencyKey,
    state_json: String,
    request_fingerprint: RequestFingerprint,
    event: NewEvent,
}

impl PreparedMutation {
    fn create_request(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        expected_room_revision: Option<terminalq_domain::ids::Revision>,
        captured_at: &str,
    ) -> CreateResourceMutation {
        CreateResourceMutation {
            actor_principal_id: actor_principal_id.clone(),
            operation: format!("synthetic.{}", self.job_key),
            idempotency_key: self.idempotency_key.clone(),
            request_fingerprint: self.request_fingerprint.clone(),
            room_id: room_id.clone(),
            resource_id: self.resource_id.clone(),
            expected_room_revision,
            state_json: self.state_json.clone(),
            occurred_at: captured_at.to_string(),
            events: vec![self.event.clone()],
        }
    }
}

struct CommittedMutation {
    job_key: String,
    event_type: SyntheticEventType,
    resource_id: ResourceId,
    entity_revision: u64,
    room_revision: u64,
    event_sequence: i64,
    captured_at: String,
}

/// Runs synthetic work through the real authorization, atomic mutation,
/// idempotency and durable event store while all nondeterministic inputs remain
/// explicit scripts.
pub struct SyntheticRuntime {
    store: AtomicMutationStore,
    clock: ScriptedClock,
    ids: ScriptedIdentifiers,
    scheduler: ScriptedScheduler,
    adapter: ScriptedAdapter,
}

impl SyntheticRuntime {
    pub fn new(
        store: AtomicMutationStore,
        clock: ScriptedClock,
        ids: ScriptedIdentifiers,
        scheduler: ScriptedScheduler,
        adapter: ScriptedAdapter,
    ) -> Self {
        Self {
            store,
            clock,
            ids,
            scheduler,
            adapter,
        }
    }

    pub async fn run(mut self, plan: SyntheticPlan) -> Result<SyntheticRun, SyntheticError> {
        let room_id = RoomId::parse(&plan.room_id)
            .map_err(|error| SyntheticError::Script(error.to_string()))?;
        let actor_principal_id = PrincipalId::parse(&plan.actor_principal_id)
            .map_err(|error| SyntheticError::Script(error.to_string()))?;
        let ordered_jobs = self.scheduler.ordered_jobs(&plan)?;
        if ordered_jobs.is_empty() {
            return Err(SyntheticError::Script(
                "synthetic plan must contain at least one job".to_string(),
            ));
        }
        self.ids.ensure_unique()?;

        let mut prepared = Vec::with_capacity(ordered_jobs.len());
        for job in ordered_jobs {
            let response = self.adapter.execute(&job.key)?;
            let occurred_at = self.clock.next_timestamp()?;
            let resource_id_text = self.ids.next_resource()?;
            let event_id_text = self.ids.next_event()?;
            let idempotency_key_text = self.ids.next_idempotency_key()?;
            let resource_id = ResourceId::parse(&resource_id_text)
                .map_err(|error| SyntheticError::Script(error.to_string()))?;
            let event_id = EventId::parse(&event_id_text)
                .map_err(|error| SyntheticError::Script(error.to_string()))?;
            let idempotency_key = IdempotencyKey::parse(&idempotency_key_text)
                .map_err(|error| SyntheticError::Script(error.to_string()))?;
            let payload = event_payload(job.event_type, &resource_id_text, response.clone())?;
            let event = NewEvent::new(
                event_id,
                job.event_type.as_str(),
                payload.to_string(),
                &occurred_at,
            )?;
            let state = json!({
                "event_type": job.event_type.as_str(),
                "job_key": job.key,
                "occurred_at": occurred_at,
                "output": response,
                "synthetic": true
            });
            let state_json = state.to_string();
            let fingerprint = serde_json::to_vec(&json!({
                "job_key": job.key,
                "output": state["output"]
            }))
            .map_err(|error| SyntheticError::Script(error.to_string()))?;
            prepared.push(PreparedMutation {
                job_key: job.key.clone(),
                event_type: job.event_type,
                resource_id,
                idempotency_key,
                state_json,
                request_fingerprint: RequestFingerprint::from_bytes(fingerprint),
                event,
            });
        }
        let scripted_captured_at = self.clock.next_timestamp()?;
        self.clock.ensure_consumed()?;
        self.ids.ensure_consumed()?;
        self.adapter.ensure_consumed()?;

        let mut captured_at = None;
        let mut missing_receipt_count = 0;
        for mutation in &prepared {
            let request =
                mutation.create_request(&actor_principal_id, &room_id, None, &scripted_captured_at);
            if let Some(outcome) = self.store.preflight_create_resource(&request).await? {
                let replayed = committed_from_outcome(mutation, &outcome)?;
                match &captured_at {
                    Some(timestamp) if timestamp != &replayed.captured_at => {
                        return Err(SyntheticError::Script(
                            "synthetic mutation receipts disagree on the capture timestamp"
                                .to_string(),
                        ));
                    }
                    Some(_) => {}
                    None => captured_at = Some(replayed.captured_at),
                }
            } else {
                missing_receipt_count += 1;
            }
        }
        let captured_at = match captured_at {
            Some(timestamp) if missing_receipt_count > 0 && timestamp != scripted_captured_at => {
                return Err(SyntheticError::Script(
                    "partially committed synthetic run has a different capture timestamp"
                        .to_string(),
                ));
            }
            Some(timestamp) => timestamp,
            None => scripted_captured_at,
        };

        let mut relevant_sequences = BTreeSet::new();
        let mut committed = Vec::with_capacity(prepared.len());
        for mutation in &prepared {
            let expected_room_revision = self.store.room_revision(&room_id).await?;
            let outcome = self
                .store
                .create_resource(mutation.create_request(
                    &actor_principal_id,
                    &room_id,
                    Some(expected_room_revision),
                    &captured_at,
                ))
                .await?;
            let committed_mutation = committed_from_outcome(mutation, &outcome)?;
            if committed_mutation.captured_at != captured_at {
                return Err(SyntheticError::Script(
                    "synthetic mutation receipt changed after preflight".to_string(),
                ));
            }
            relevant_sequences.insert(committed_mutation.event_sequence);
            committed.push(committed_mutation);
        }
        committed.sort_by_key(|mutation| mutation.event_sequence);

        let durable_events = self.store.committed_events(&room_id, 0).await?;
        let events_by_sequence: BTreeMap<i64, &DurableEvent> = durable_events
            .iter()
            .filter(|event| relevant_sequences.contains(&event.room_sequence()))
            .map(|event| (event.room_sequence(), event))
            .collect();
        if events_by_sequence.len() != relevant_sequences.len() {
            return Err(SyntheticError::Script(
                "synthetic mutation receipt refers to a missing durable event".to_string(),
            ));
        }
        let resources = committed
            .iter()
            .map(|mutation| {
                let event = events_by_sequence
                    .get(&mutation.event_sequence)
                    .copied()
                    .ok_or_else(|| {
                        SyntheticError::Script(format!(
                            "durable event sequence {} is missing",
                            mutation.event_sequence
                        ))
                    })?;
                resource_snapshot_from_event(mutation, event)
            })
            .collect::<Result<Vec<_>, SyntheticError>>()?;
        let events = relevant_sequences
            .iter()
            .map(|sequence| {
                let event = events_by_sequence.get(sequence).copied().ok_or_else(|| {
                    SyntheticError::Script(format!("durable event sequence {sequence} is missing"))
                })?;
                synthetic_event_from_durable(event)
            })
            .collect::<Result<Vec<_>, SyntheticError>>()?;
        let revision = committed
            .iter()
            .map(|mutation| mutation.room_revision)
            .max()
            .ok_or_else(|| SyntheticError::Script("synthetic result is empty".to_string()))?;
        let watermark = relevant_sequences
            .last()
            .copied()
            .ok_or_else(|| SyntheticError::Script("synthetic result has no events".to_string()))?;

        Ok(SyntheticRun {
            snapshot: SyntheticSnapshot {
                room_id: room_id.to_string(),
                revision,
                watermark,
                captured_at,
                resources,
            },
            events,
        })
    }
}

fn committed_from_outcome(
    mutation: &PreparedMutation,
    outcome: &CreateResourceOutcome,
) -> Result<CommittedMutation, SyntheticError> {
    let receipt = outcome.receipt();
    if !outcome.replayed() && receipt.resource_id() != &mutation.resource_id {
        return Err(SyntheticError::Script(
            "new synthetic commit returned a different resource id".to_string(),
        ));
    }
    if receipt.first_event_sequence() != receipt.last_event_sequence() {
        return Err(SyntheticError::Script(
            "synthetic mutation receipt must identify exactly one durable event".to_string(),
        ));
    }
    Ok(CommittedMutation {
        job_key: mutation.job_key.clone(),
        event_type: mutation.event_type,
        resource_id: receipt.resource_id().clone(),
        entity_revision: receipt.entity_revision().get(),
        room_revision: receipt.room_revision().get(),
        event_sequence: receipt.first_event_sequence(),
        captured_at: receipt.occurred_at().to_string(),
    })
}

fn resource_snapshot_from_event(
    mutation: &CommittedMutation,
    event: &DurableEvent,
) -> Result<SyntheticResourceSnapshot, SyntheticError> {
    if event.entity_revision().get() != mutation.entity_revision {
        return Err(SyntheticError::Script(format!(
            "durable event sequence {} has an unexpected entity revision",
            mutation.event_sequence
        )));
    }
    if event.event_type() != mutation.event_type.as_str() {
        return Err(SyntheticError::Script(format!(
            "durable event sequence {} has an unexpected event type",
            mutation.event_sequence
        )));
    }
    let Value::Object(mut output) = serde_json::from_str(event.payload_json())
        .map_err(|error| SyntheticError::Script(error.to_string()))?
    else {
        return Err(SyntheticError::Script(format!(
            "durable event sequence {} does not contain an object payload",
            mutation.event_sequence
        )));
    };
    let persisted_resource_id = output
        .remove(mutation.event_type.entity_field())
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| {
            SyntheticError::Script(format!(
                "durable event sequence {} is missing its resource id",
                mutation.event_sequence
            ))
        })?;
    if persisted_resource_id != mutation.resource_id.as_str() {
        return Err(SyntheticError::Script(format!(
            "durable event sequence {} refers to a different resource",
            mutation.event_sequence
        )));
    }

    Ok(SyntheticResourceSnapshot {
        resource_id: mutation.resource_id.to_string(),
        revision: mutation.entity_revision,
        state: json!({
            "event_type": event.event_type(),
            "job_key": mutation.job_key,
            "occurred_at": event.occurred_at(),
            "output": Value::Object(output),
            "synthetic": true
        }),
    })
}

fn synthetic_event_from_durable(event: &DurableEvent) -> Result<SyntheticEvent, SyntheticError> {
    Ok(SyntheticEvent {
        event_id: event.event_id().to_string(),
        room_sequence: event.room_sequence(),
        entity_revision: event.entity_revision().get(),
        event_type: event.event_type().to_string(),
        occurred_at: event.occurred_at().to_string(),
        payload: serde_json::from_str(event.payload_json())
            .map_err(|error| SyntheticError::Script(error.to_string()))?,
    })
}

fn event_payload(
    event_type: SyntheticEventType,
    resource_id: &str,
    response: Value,
) -> Result<Value, SyntheticError> {
    let Value::Object(mut payload) = response else {
        return Err(SyntheticError::Script(
            "scripted adapter response must be a JSON object".to_string(),
        ));
    };
    insert_controlled_field(&mut payload, event_type.entity_field(), resource_id)?;
    Ok(Value::Object(payload))
}

fn insert_controlled_field(
    payload: &mut Map<String, Value>,
    field: &str,
    value: &str,
) -> Result<(), SyntheticError> {
    if payload
        .insert(field.to_string(), Value::String(value.to_string()))
        .is_some()
    {
        return Err(SyntheticError::Script(format!(
            "scripted adapter must not supply runtime-controlled field {field:?}"
        )));
    }
    Ok(())
}
