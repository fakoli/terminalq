//! Short, serialized SQLite transactions for durable state and events.

use crate::dispatch::EventDispatchHandle;
pub use crate::events::DurableEvent;
use crate::events::{EventStore, EventStoreError, ReplayReset};
use crate::idempotency::{
    NewIdempotencyRecord, RequestFingerprint, StoredIdempotencyRecord, insert_record, load_record,
};
use crate::migrations::MigrationError;
use chrono::DateTime;
use serde::Deserialize;
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Sqlite, SqliteConnection, SqlitePool, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};

/// A durable event to append in the same transaction as its entity state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    event_id: EventId,
    event_type: String,
    payload_json: String,
    occurred_at: String,
    binding: EventBinding,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EventBinding {
    Entity(ResourceId),
    EntityRevision(ResourceId, Revision),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmissionFilingPayload {
    submission_id: String,
    step_id: String,
    label: String,
    status: FilingStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum FilingStatus {
    Pending,
    Active,
    Complete,
    Skipped,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContributionCreatedPayload {
    contribution_id: String,
    order: u64,
    author: ContributionAuthor,
    contribution_kind: ContributionKind,
    title: String,
    summary: String,
    status: ContributionStatus,
    stance: Option<ContributionStance>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContributionAuthor {
    principal_id: String,
    kind: PrincipalKind,
    display_name: String,
    #[serde(default)]
    handle: OptionalHandle,
}

#[derive(Default)]
struct OptionalHandle;

impl<'de> Deserialize<'de> for OptionalHandle {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer).map(|_| Self)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum PrincipalKind {
    Human,
    Bot,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ContributionKind {
    Message,
    Dispatch,
    Synthesis,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ContributionStatus {
    Filing,
    Filed,
    Superseded,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ContributionStance {
    Supports,
    Challenges,
    Neutral,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactPublishedPayload {
    artifact_id: String,
    artifact_kind: ArtifactKind,
    revision: u64,
    version: Option<u64>,
    status: ArtifactStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ArtifactKind {
    Briefing,
    Mandate,
    Book,
    Ledger,
    Verdict,
    Watchlist,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ArtifactStatus {
    Current,
    Superseded,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MandateUpdatedPayload {
    artifact_id: String,
    revision: u64,
    risk_band: String,
    horizon: String,
    coverage: String,
    summary: String,
    rebrief_status: MandateUpdatedRebriefStatus,
    #[serde(default)]
    superseded_artifact_id: Option<String>,
    #[serde(default)]
    briefing_artifact_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum MandateUpdatedRebriefStatus {
    Queued,
    Completed,
}

struct OptionalStrict<T>(Option<T>);

impl<T> Default for OptionalStrict<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for OptionalStrict<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        T::deserialize(deserializer).map(|value| Self(Some(value)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RuntimeExecutionMode {
    Synthetic,
    Live,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RuntimeBotRunEventStatus {
    Queued,
    Running,
    AwaitingApproval,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    Interrupted,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BotRunStatusPayload {
    run_id: String,
    turn_id: String,
    bot_id: String,
    bot_version: u64,
    status: RuntimeBotRunEventStatus,
    revision: u64,
    execution_generation: u64,
    execution_mode: RuntimeExecutionMode,
    #[serde(default)]
    has_uncertain_external_effect: OptionalStrict<bool>,
    #[serde(default)]
    contribution_id: Option<String>,
    #[serde(default)]
    failure_code: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ToolCallEventStatus {
    Requested,
    AwaitingApproval,
    Authorized,
    Running,
    Completed,
    Denied,
    Failed,
    Cancelled,
    TimedOut,
    Uncertain,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolCallStatusPayload {
    tool_call_id: String,
    run_id: String,
    turn_id: String,
    bot_id: String,
    tool_id: String,
    tool_version: String,
    status: ToolCallEventStatus,
    revision: u64,
    execution_generation: u64,
    execution_mode: RuntimeExecutionMode,
    #[serde(default)]
    approval_id: Option<String>,
    #[serde(default)]
    evidence_ids: OptionalStrict<Vec<String>>,
    #[serde(default)]
    safe_input_summary: OptionalStrict<String>,
    #[serde(default)]
    outcome_summary: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DisclosureAudienceEventKind {
    PrivateOwner,
    Room,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DestinationEventKind {
    Local,
    External,
    PaidApi,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalRequestedPayload {
    approval_id: String,
    run_id: String,
    tool_call_id: String,
    requester_bot_id: String,
    owner_principal_id: String,
    tool_id: String,
    tool_version: String,
    canonical_args_digest: String,
    target_resource_id: String,
    disclosure_audience_kind: DisclosureAudienceEventKind,
    destination_kind: DestinationEventKind,
    policy_revision: u64,
    max_uses: u64,
    expires_at: String,
    revision: u64,
    #[serde(default)]
    purpose: OptionalStrict<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ApprovalResolvedEventStatus {
    Approved,
    Denied,
    Cancelled,
    Expired,
    Consumed,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ApprovalEventDecisionKind {
    Approve,
    Deny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalResolvedPayload {
    approval_id: String,
    run_id: String,
    tool_call_id: String,
    status: ApprovalResolvedEventStatus,
    revision: u64,
    policy_revision: u64,
    uses_consumed: u64,
    #[serde(default)]
    authorizer_principal_id: Option<String>,
    #[serde(default)]
    decision: Option<ApprovalEventDecisionKind>,
    #[serde(default)]
    resolved_at: OptionalStrict<String>,
    #[serde(default)]
    resumed_run_id: Option<String>,
    #[serde(default)]
    published_contribution_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ServiceProviderEventKind {
    Portfolio,
    Watchlist,
    MarketData,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ServiceVaultEventStatus {
    Available,
    Unavailable,
    Revoked,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ServiceRevokedEventStatus {
    Revoked,
    Unavailable,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceRevokedPayload {
    binding_id: String,
    owner_principal_id: String,
    provider: ServiceProviderEventKind,
    vault_status: ServiceVaultEventStatus,
    status: ServiceRevokedEventStatus,
    revocation_epoch: u64,
    policy_version: u64,
    revision: u64,
    #[serde(default)]
    invalidated_disclosure_count: OptionalStrict<u64>,
    revoked_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DisclosureAudienceScopeEvent {
    OwnerOnly,
    RoomMembers,
    RoomAllParticipants,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DisclosureRequestedEventStatus {
    Pending,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DisclosureRequestedPayload {
    disclosure_id: String,
    owner_principal_id: String,
    requester_bot_id: String,
    source_run_id: String,
    destination_room_id: String,
    audience_scope: DisclosureAudienceScopeEvent,
    content_sha256: String,
    policy_version: u64,
    status: DisclosureRequestedEventStatus,
    revision: u64,
    expires_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DisclosureResolvedEventStatus {
    Approved,
    Denied,
    Expired,
    Invalidated,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DisclosureEventDecisionKind {
    ApproveOnce,
    Deny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DisclosureResolvedPayload {
    disclosure_id: String,
    owner_principal_id: String,
    destination_room_id: String,
    status: DisclosureResolvedEventStatus,
    #[serde(default)]
    decision: Option<DisclosureEventDecisionKind>,
    #[serde(default)]
    published_contribution_id: Option<String>,
    #[serde(default)]
    resumed_run_id: Option<String>,
    #[serde(default)]
    invalidation_reason: Option<String>,
    policy_version: u64,
    revision: u64,
    resolved_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MemoryScopeEventKind {
    UserPrivate,
    UserBot,
    RoomShared,
    RoomBot,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ResourceVisibilityEventKind {
    OwnerPrivate,
    RoomShared,
    Restricted,
    Deleted,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MemoryConfirmationEventStatus {
    Confirmed,
    Inferred,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MemoryLifecycleEventStatus {
    Active,
    Superseded,
    Excluded,
    Forgetting,
    Forgotten,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryUpdatedPayload {
    memory_id: String,
    owner_principal_id: String,
    scope: MemoryScopeEventKind,
    visibility: ResourceVisibilityEventKind,
    confirmation_status: MemoryConfirmationEventStatus,
    status: MemoryLifecycleEventStatus,
    version: u64,
    revision: u64,
    policy_version: u64,
    #[serde(default)]
    excluded_from_recall: OptionalStrict<bool>,
    #[serde(default)]
    supersedes_memory_id: Option<String>,
    #[serde(default)]
    superseded_by_memory_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DeletionTargetEventKind {
    SavedMemory,
    TemporaryRoom,
    ServiceBinding,
    DerivedArtifact,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DeletionJobEventStatus {
    Queued,
    InProgress,
    Completed,
    Failed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeletionProgressedPayload {
    deletion_id: String,
    owner_principal_id: String,
    target_kind: DeletionTargetEventKind,
    target_id_digest: String,
    status: DeletionJobEventStatus,
    completed_surface_count: u64,
    total_surface_count: u64,
    revision: u64,
    updated_at: String,
    #[serde(default)]
    completed_at: Option<String>,
}

impl NewEvent {
    pub fn new(
        event_id: EventId,
        event_type: impl Into<String>,
        payload_json: impl Into<String>,
        occurred_at: impl Into<String>,
    ) -> Result<Self, MutationError> {
        let event_type = event_type.into();
        let payload_json = payload_json.into();
        let occurred_at = occurred_at.into();
        validate_json_object(&payload_json, "event payload must be a valid JSON object")?;
        let binding = parse_event_payload(&event_type, &payload_json)?;
        validate_utc_timestamp(
            &occurred_at,
            "event timestamp must be an RFC 3339 UTC timestamp ending in Z",
        )?;
        Ok(Self {
            event_id,
            event_type,
            payload_json,
            occurred_at,
            binding,
        })
    }

    pub fn payload_json(&self) -> &str {
        &self.payload_json
    }

    fn validate_binding(
        &self,
        resource_id: &ResourceId,
        entity_revision: Option<Revision>,
    ) -> Result<(), MutationError> {
        validate_event_binding(&self.binding, resource_id, entity_revision)
    }
}

fn validate_event_binding(
    binding: &EventBinding,
    resource_id: &ResourceId,
    entity_revision: Option<Revision>,
) -> Result<(), MutationError> {
    let (payload_id, payload_revision) = match binding {
        EventBinding::Entity(payload_id) => (payload_id, None),
        EventBinding::EntityRevision(payload_id, revision) => (payload_id, Some(*revision)),
    };
    if payload_id != resource_id {
        return Err(MutationError::InvalidMutation(
            "event payload entity id must match the mutated resource",
        ));
    }
    if let (Some(payload_revision), Some(entity_revision)) = (payload_revision, entity_revision) {
        if payload_revision != entity_revision {
            return Err(MutationError::InvalidMutation(
                "event payload revision must match the committed entity revision",
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_persisted_event_payload(
    event_type: &str,
    payload_json: &str,
    entity_id: &ResourceId,
    entity_revision: Revision,
) -> Result<(), &'static str> {
    let binding = parse_event_payload(event_type, payload_json)
        .map_err(|_| "durable event payload does not match its declared contract")?;
    validate_event_binding(&binding, entity_id, Some(entity_revision))
        .map_err(|_| "durable event payload does not match its persisted entity binding")
}

fn parse_event_payload(
    event_type: &str,
    payload_json: &str,
) -> Result<EventBinding, MutationError> {
    match event_type {
        "submission.filing" => {
            let payload: SubmissionFilingPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "submission.filing payload must match contracts/events.yaml",
                    )
                })?;
            let _ = (&payload.label, &payload.status);
            let SubmissionFilingPayload {
                submission_id,
                step_id,
                label: _,
                status: _,
            } = payload;
            validate_contract_identifier(
                &step_id,
                "submission.filing step_id must match the contract identifier pattern",
            )?;
            Ok(EventBinding::Entity(parse_event_resource_id(
                submission_id,
            )?))
        }
        "contribution.created" => {
            let payload: ContributionCreatedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "contribution.created payload must match contracts/events.yaml",
                    )
                })?;
            let _ = (
                &payload.contribution_kind,
                &payload.title,
                &payload.summary,
                &payload.status,
                &payload.stance,
                &payload.author.kind,
                &payload.author.display_name,
                &payload.author.handle,
            );
            let ContributionCreatedPayload {
                contribution_id,
                order,
                author,
                contribution_kind: _,
                title: _,
                summary: _,
                status: _,
                stance: _,
            } = payload;
            if order == 0 {
                return Err(MutationError::InvalidMutation(
                    "contribution.created order must be at least one",
                ));
            }
            let ContributionAuthor {
                principal_id,
                kind: _,
                display_name: _,
                handle: _,
            } = author;
            validate_contract_identifier(
                &principal_id,
                "contribution.created author principal_id must match the contract identifier pattern",
            )?;
            Ok(EventBinding::Entity(parse_event_resource_id(
                contribution_id,
            )?))
        }
        "artifact.published" => {
            let payload: ArtifactPublishedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "artifact.published payload must match contracts/events.yaml",
                    )
                })?;
            let _ = (&payload.artifact_kind, &payload.status);
            let ArtifactPublishedPayload {
                artifact_id,
                artifact_kind: _,
                revision,
                version,
                status: _,
            } = payload;
            let revision = Revision::new(revision).map_err(|_| {
                MutationError::InvalidMutation(
                    "artifact.published revision must be a positive SQLite revision",
                )
            })?;
            if revision == Revision::zero() {
                return Err(MutationError::InvalidMutation(
                    "artifact.published revision must be at least one",
                ));
            }
            if version == Some(0) {
                return Err(MutationError::InvalidMutation(
                    "artifact.published version must be at least one",
                ));
            }
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(artifact_id)?,
                revision,
            ))
        }
        "mandate.updated" => {
            let payload: MandateUpdatedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "mandate.updated payload must match contracts/events.yaml",
                    )
                })?;
            let _ = &payload.rebrief_status;
            let MandateUpdatedPayload {
                artifact_id,
                revision,
                risk_band,
                horizon,
                coverage,
                summary,
                rebrief_status: _,
                superseded_artifact_id,
                briefing_artifact_id,
            } = payload;
            let revision = Revision::new(revision).map_err(|_| {
                MutationError::InvalidMutation(
                    "mandate.updated revision must be a positive SQLite revision",
                )
            })?;
            if revision == Revision::zero() {
                return Err(MutationError::InvalidMutation(
                    "mandate.updated revision must be at least one",
                ));
            }
            if !(1..=64).contains(&risk_band.chars().count()) {
                return Err(MutationError::InvalidMutation(
                    "mandate.updated risk_band must be between 1 and 64 characters",
                ));
            }
            if !(1..=64).contains(&horizon.chars().count()) {
                return Err(MutationError::InvalidMutation(
                    "mandate.updated horizon must be between 1 and 64 characters",
                ));
            }
            if !(1..=64).contains(&coverage.chars().count()) {
                return Err(MutationError::InvalidMutation(
                    "mandate.updated coverage must be between 1 and 64 characters",
                ));
            }
            if summary.is_empty() {
                return Err(MutationError::InvalidMutation(
                    "mandate.updated summary must not be empty",
                ));
            }
            if let Some(superseded_id) = superseded_artifact_id.as_deref() {
                validate_contract_identifier(
                    superseded_id,
                    "mandate.updated superseded_artifact_id must match the contract identifier pattern",
                )?;
            }
            if let Some(briefing_id) = briefing_artifact_id.as_deref() {
                validate_contract_identifier(
                    briefing_id,
                    "mandate.updated briefing_artifact_id must match the contract identifier pattern",
                )?;
            }
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(artifact_id)?,
                revision,
            ))
        }
        "botrun.status" => {
            let payload: BotRunStatusPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "botrun.status payload must match contracts/events.yaml",
                    )
                })?;
            let _ = (
                &payload.status,
                &payload.execution_mode,
                &payload.has_uncertain_external_effect.0,
            );
            let BotRunStatusPayload {
                run_id,
                turn_id,
                bot_id,
                bot_version,
                status: _,
                revision,
                execution_generation,
                execution_mode: _,
                has_uncertain_external_effect: _,
                contribution_id,
                failure_code,
            } = payload;
            validate_contract_identifier(
                &turn_id,
                "botrun.status turn_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &bot_id,
                "botrun.status bot_id must match the contract identifier pattern",
            )?;
            validate_positive_sqlite_int(
                bot_version,
                "botrun.status bot_version must be a positive SQLite integer",
            )?;
            let revision = parse_positive_event_revision(
                revision,
                "botrun.status revision must be at least one",
            )?;
            validate_positive_sqlite_int(
                execution_generation,
                "botrun.status execution_generation must be a positive SQLite integer",
            )?;
            if let Some(contribution_id) = contribution_id.as_deref() {
                validate_contract_identifier(
                    contribution_id,
                    "botrun.status contribution_id must match the contract identifier pattern",
                )?;
            }
            if let Some(failure_code) = failure_code.as_deref() {
                validate_dotted_code(
                    failure_code,
                    "botrun.status failure_code must match ^[a-z][a-z0-9_.]*$",
                )?;
            }
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(run_id)?,
                revision,
            ))
        }
        "toolcall.status" => {
            let payload: ToolCallStatusPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "toolcall.status payload must match contracts/events.yaml",
                    )
                })?;
            let _ = (&payload.status, &payload.execution_mode);
            let ToolCallStatusPayload {
                tool_call_id,
                run_id,
                turn_id,
                bot_id,
                tool_id,
                tool_version,
                status: _,
                revision,
                execution_generation,
                execution_mode: _,
                approval_id,
                evidence_ids,
                safe_input_summary,
                outcome_summary,
            } = payload;
            validate_contract_identifier(
                &run_id,
                "toolcall.status run_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &turn_id,
                "toolcall.status turn_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &bot_id,
                "toolcall.status bot_id must match the contract identifier pattern",
            )?;
            validate_runtime_slug(
                &tool_id,
                "toolcall.status tool_id must match the runtime slug pattern",
            )?;
            validate_tool_version(
                &tool_version,
                "toolcall.status tool_version must match the tool version pattern",
            )?;
            let revision = parse_positive_event_revision(
                revision,
                "toolcall.status revision must be at least one",
            )?;
            validate_positive_sqlite_int(
                execution_generation,
                "toolcall.status execution_generation must be a positive SQLite integer",
            )?;
            if let Some(approval_id) = approval_id.as_deref() {
                validate_contract_identifier(
                    approval_id,
                    "toolcall.status approval_id must match the contract identifier pattern",
                )?;
            }
            if let Some(evidence_ids) = evidence_ids.0 {
                let mut seen = BTreeSet::new();
                for evidence_id in &evidence_ids {
                    validate_contract_identifier(
                        evidence_id,
                        "toolcall.status evidence_ids items must match the contract identifier pattern",
                    )?;
                    if !seen.insert(evidence_id.as_str()) {
                        return Err(MutationError::InvalidMutation(
                            "toolcall.status evidence_ids must not contain duplicates",
                        ));
                    }
                }
            }
            if let Some(summary) = safe_input_summary.0.as_deref() {
                if summary.trim().is_empty() || summary.chars().count() > 500 {
                    return Err(MutationError::InvalidMutation(
                        "toolcall.status safe_input_summary must be non-blank and at most 500 characters",
                    ));
                }
            }
            if let Some(summary) = outcome_summary.as_deref() {
                if summary.chars().count() > 500 {
                    return Err(MutationError::InvalidMutation(
                        "toolcall.status outcome_summary must be at most 500 characters",
                    ));
                }
            }
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(tool_call_id)?,
                revision,
            ))
        }
        "approval.requested" => {
            let payload: ApprovalRequestedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "approval.requested payload must match contracts/events.yaml",
                    )
                })?;
            let _ = (&payload.disclosure_audience_kind, &payload.destination_kind);
            let ApprovalRequestedPayload {
                approval_id,
                run_id,
                tool_call_id,
                requester_bot_id,
                owner_principal_id,
                tool_id,
                tool_version,
                canonical_args_digest,
                target_resource_id,
                disclosure_audience_kind: _,
                destination_kind: _,
                policy_revision,
                max_uses,
                expires_at,
                revision,
                purpose,
            } = payload;
            validate_contract_identifier(
                &run_id,
                "approval.requested run_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &tool_call_id,
                "approval.requested tool_call_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &requester_bot_id,
                "approval.requested requester_bot_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &owner_principal_id,
                "approval.requested owner_principal_id must match the contract identifier pattern",
            )?;
            validate_runtime_slug(
                &tool_id,
                "approval.requested tool_id must match the runtime slug pattern",
            )?;
            validate_tool_version(
                &tool_version,
                "approval.requested tool_version must match the tool version pattern",
            )?;
            validate_sha256_hex(
                &canonical_args_digest,
                "approval.requested canonical_args_digest must be a 64-char lowercase SHA-256 hex digest",
            )?;
            validate_contract_identifier(
                &target_resource_id,
                "approval.requested target_resource_id must match the contract identifier pattern",
            )?;
            validate_non_negative_sqlite_int(
                policy_revision,
                "approval.requested policy_revision must fit a non-negative SQLite integer",
            )?;
            if max_uses != 1 {
                return Err(MutationError::InvalidMutation(
                    "approval.requested max_uses must be 1 (standing approvals are forbidden)",
                ));
            }
            validate_utc_timestamp(
                &expires_at,
                "approval.requested expires_at must be an RFC 3339 UTC timestamp ending in Z",
            )?;
            let revision = parse_positive_event_revision(
                revision,
                "approval.requested revision must be at least one",
            )?;
            if let Some(purpose) = purpose.0.as_deref() {
                if purpose.trim().is_empty() || purpose.chars().count() > 400 {
                    return Err(MutationError::InvalidMutation(
                        "approval.requested purpose must be non-blank and at most 400 characters",
                    ));
                }
            }
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(approval_id)?,
                revision,
            ))
        }
        "approval.resolved" => {
            let payload: ApprovalResolvedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "approval.resolved payload must match contracts/events.yaml",
                    )
                })?;
            let ApprovalResolvedPayload {
                approval_id,
                run_id,
                tool_call_id,
                status,
                revision,
                policy_revision,
                uses_consumed,
                authorizer_principal_id,
                decision,
                resolved_at,
                resumed_run_id,
                published_contribution_id,
            } = payload;
            validate_contract_identifier(
                &run_id,
                "approval.resolved run_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &tool_call_id,
                "approval.resolved tool_call_id must match the contract identifier pattern",
            )?;
            let revision = parse_positive_event_revision(
                revision,
                "approval.resolved revision must be at least one",
            )?;
            validate_non_negative_sqlite_int(
                policy_revision,
                "approval.resolved policy_revision must fit a non-negative SQLite integer",
            )?;
            if uses_consumed > 1 {
                return Err(MutationError::InvalidMutation(
                    "approval.resolved uses_consumed must be 0 or 1",
                ));
            }
            if let Some(authorizer) = authorizer_principal_id.as_deref() {
                validate_contract_identifier(
                    authorizer,
                    "approval.resolved authorizer_principal_id must match the contract identifier pattern",
                )?;
            }
            if let Some(resumed_run) = resumed_run_id.as_deref() {
                validate_contract_identifier(
                    resumed_run,
                    "approval.resolved resumed_run_id must match the contract identifier pattern",
                )?;
            }
            if let Some(published_ctb) = published_contribution_id.as_deref() {
                validate_contract_identifier(
                    published_ctb,
                    "approval.resolved published_contribution_id must match the contract identifier pattern",
                )?;
            }
            let coherent = match status {
                ApprovalResolvedEventStatus::Approved => {
                    uses_consumed == 0
                        && authorizer_principal_id.is_some()
                        && matches!(decision, Some(ApprovalEventDecisionKind::Approve))
                        && published_contribution_id.is_none()
                }
                ApprovalResolvedEventStatus::Denied => {
                    uses_consumed == 0
                        && authorizer_principal_id.is_some()
                        && matches!(decision, Some(ApprovalEventDecisionKind::Deny))
                        && resumed_run_id.is_none()
                        && published_contribution_id.is_none()
                }
                ApprovalResolvedEventStatus::Consumed => {
                    uses_consumed == 1
                        && authorizer_principal_id.is_some()
                        && matches!(decision, Some(ApprovalEventDecisionKind::Approve))
                }
                ApprovalResolvedEventStatus::Cancelled | ApprovalResolvedEventStatus::Expired => {
                    uses_consumed == 0
                        && resumed_run_id.is_none()
                        && published_contribution_id.is_none()
                        && ((authorizer_principal_id.is_none() && decision.is_none())
                            || (authorizer_principal_id.is_some()
                                && matches!(decision, Some(ApprovalEventDecisionKind::Approve))))
                }
            };
            if !coherent {
                return Err(MutationError::InvalidMutation(
                    "approval.resolved status, uses_consumed, decision and authorizer must be mutually consistent",
                ));
            }
            if let Some(resolved_at) = resolved_at.0.as_deref() {
                validate_utc_timestamp(
                    resolved_at,
                    "approval.resolved resolved_at must be an RFC 3339 UTC timestamp ending in Z",
                )?;
            }
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(approval_id)?,
                revision,
            ))
        }
        "service.revoked" => {
            let payload: ServiceRevokedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "service.revoked payload must match contracts/events.yaml",
                    )
                })?;
            let _ = (&payload.provider, &payload.vault_status, &payload.status);
            let ServiceRevokedPayload {
                binding_id,
                owner_principal_id,
                provider: _,
                vault_status: _,
                status: _,
                revocation_epoch,
                policy_version,
                revision,
                invalidated_disclosure_count,
                revoked_at,
            } = payload;
            validate_contract_identifier(
                &owner_principal_id,
                "service.revoked owner_principal_id must match the contract identifier pattern",
            )?;
            validate_positive_sqlite_int(
                revocation_epoch,
                "service.revoked revocation_epoch must be at least one",
            )?;
            validate_positive_sqlite_int(
                policy_version,
                "service.revoked policy_version must be at least one",
            )?;
            if let Some(count) = invalidated_disclosure_count.0 {
                validate_non_negative_sqlite_int(
                    count,
                    "service.revoked invalidated_disclosure_count must fit a non-negative SQLite integer",
                )?;
            }
            validate_utc_timestamp(
                &revoked_at,
                "service.revoked revoked_at must be an RFC 3339 UTC timestamp ending in Z",
            )?;
            let revision = parse_positive_event_revision(
                revision,
                "service.revoked revision must be at least one",
            )?;
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(binding_id)?,
                revision,
            ))
        }
        "disclosure.requested" => {
            let payload: DisclosureRequestedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "disclosure.requested payload must match contracts/events.yaml",
                    )
                })?;
            let _ = &payload.audience_scope;
            let DisclosureRequestedPayload {
                disclosure_id,
                owner_principal_id,
                requester_bot_id,
                source_run_id,
                destination_room_id,
                audience_scope: _,
                content_sha256,
                policy_version,
                status: DisclosureRequestedEventStatus::Pending,
                revision,
                expires_at,
            } = payload;
            validate_contract_identifier(
                &owner_principal_id,
                "disclosure.requested owner_principal_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &requester_bot_id,
                "disclosure.requested requester_bot_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &source_run_id,
                "disclosure.requested source_run_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &destination_room_id,
                "disclosure.requested destination_room_id must match the contract identifier pattern",
            )?;
            validate_sha256_hex(
                &content_sha256,
                "disclosure.requested content_sha256 must be a 64-char lowercase SHA-256 hex digest",
            )?;
            validate_positive_sqlite_int(
                policy_version,
                "disclosure.requested policy_version must be at least one",
            )?;
            validate_utc_timestamp(
                &expires_at,
                "disclosure.requested expires_at must be an RFC 3339 UTC timestamp ending in Z",
            )?;
            let revision = parse_positive_event_revision(
                revision,
                "disclosure.requested revision must be at least one",
            )?;
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(disclosure_id)?,
                revision,
            ))
        }
        "disclosure.resolved" => {
            let payload: DisclosureResolvedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "disclosure.resolved payload must match contracts/events.yaml",
                    )
                })?;
            let DisclosureResolvedPayload {
                disclosure_id,
                owner_principal_id,
                destination_room_id,
                status,
                decision,
                published_contribution_id,
                resumed_run_id,
                invalidation_reason,
                policy_version,
                revision,
                resolved_at,
            } = payload;
            validate_contract_identifier(
                &owner_principal_id,
                "disclosure.resolved owner_principal_id must match the contract identifier pattern",
            )?;
            validate_contract_identifier(
                &destination_room_id,
                "disclosure.resolved destination_room_id must match the contract identifier pattern",
            )?;
            if let Some(ctb_id) = published_contribution_id.as_deref() {
                validate_contract_identifier(
                    ctb_id,
                    "disclosure.resolved published_contribution_id must match the contract identifier pattern",
                )?;
            }
            if let Some(resumed_run) = resumed_run_id.as_deref() {
                validate_contract_identifier(
                    resumed_run,
                    "disclosure.resolved resumed_run_id must match the contract identifier pattern",
                )?;
            }
            if let Some(reason) = invalidation_reason.as_deref() {
                if reason.chars().count() > 200 {
                    return Err(MutationError::InvalidMutation(
                        "disclosure.resolved invalidation_reason must be at most 200 characters",
                    ));
                }
            }
            let coherent = match status {
                DisclosureResolvedEventStatus::Approved => {
                    matches!(decision, Some(DisclosureEventDecisionKind::ApproveOnce))
                }
                DisclosureResolvedEventStatus::Denied => {
                    matches!(decision, Some(DisclosureEventDecisionKind::Deny))
                        && published_contribution_id.is_none()
                        && resumed_run_id.is_none()
                }
                DisclosureResolvedEventStatus::Expired
                | DisclosureResolvedEventStatus::Invalidated => {
                    decision.is_none()
                        && published_contribution_id.is_none()
                        && resumed_run_id.is_none()
                }
            };
            if !coherent {
                return Err(MutationError::InvalidMutation(
                    "disclosure.resolved status, decision and published_contribution_id must be mutually consistent",
                ));
            }
            validate_positive_sqlite_int(
                policy_version,
                "disclosure.resolved policy_version must be at least one",
            )?;
            validate_utc_timestamp(
                &resolved_at,
                "disclosure.resolved resolved_at must be an RFC 3339 UTC timestamp ending in Z",
            )?;
            let revision = parse_positive_event_revision(
                revision,
                "disclosure.resolved revision must be at least one",
            )?;
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(disclosure_id)?,
                revision,
            ))
        }
        "memory.updated" => {
            let payload: MemoryUpdatedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "memory.updated payload must match contracts/events.yaml",
                    )
                })?;
            let _ = (
                &payload.scope,
                &payload.visibility,
                &payload.confirmation_status,
                &payload.status,
                &payload.excluded_from_recall.0,
            );
            let MemoryUpdatedPayload {
                memory_id,
                owner_principal_id,
                scope: _,
                visibility: _,
                confirmation_status: _,
                status: _,
                version,
                revision,
                policy_version,
                excluded_from_recall: _,
                supersedes_memory_id,
                superseded_by_memory_id,
            } = payload;
            validate_contract_identifier(
                &owner_principal_id,
                "memory.updated owner_principal_id must match the contract identifier pattern",
            )?;
            validate_positive_sqlite_int(version, "memory.updated version must be at least one")?;
            validate_positive_sqlite_int(
                policy_version,
                "memory.updated policy_version must be at least one",
            )?;
            if let Some(id) = supersedes_memory_id.as_deref() {
                validate_contract_identifier(
                    id,
                    "memory.updated supersedes_memory_id must match the contract identifier pattern",
                )?;
            }
            if let Some(id) = superseded_by_memory_id.as_deref() {
                validate_contract_identifier(
                    id,
                    "memory.updated superseded_by_memory_id must match the contract identifier pattern",
                )?;
            }
            let revision = parse_positive_event_revision(
                revision,
                "memory.updated revision must be at least one",
            )?;
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(memory_id)?,
                revision,
            ))
        }
        "deletion.progressed" => {
            let payload: DeletionProgressedPayload =
                serde_json::from_str(payload_json).map_err(|_| {
                    MutationError::InvalidMutation(
                        "deletion.progressed payload must match contracts/events.yaml",
                    )
                })?;
            let _ = (&payload.target_kind, &payload.status);
            let DeletionProgressedPayload {
                deletion_id,
                owner_principal_id,
                target_kind: _,
                target_id_digest,
                status: _,
                completed_surface_count,
                total_surface_count,
                revision,
                updated_at,
                completed_at,
            } = payload;
            validate_contract_identifier(
                &owner_principal_id,
                "deletion.progressed owner_principal_id must match the contract identifier pattern",
            )?;
            validate_sha256_hex(
                &target_id_digest,
                "deletion.progressed target_id_digest must be a 64-char lowercase SHA-256 hex digest",
            )?;
            validate_positive_sqlite_int(
                total_surface_count,
                "deletion.progressed total_surface_count must be at least one",
            )?;
            validate_non_negative_sqlite_int(
                completed_surface_count,
                "deletion.progressed completed_surface_count must fit a non-negative SQLite integer",
            )?;
            if completed_surface_count > total_surface_count {
                return Err(MutationError::InvalidMutation(
                    "deletion.progressed completed_surface_count must not exceed total_surface_count",
                ));
            }
            validate_utc_timestamp(
                &updated_at,
                "deletion.progressed updated_at must be an RFC 3339 UTC timestamp ending in Z",
            )?;
            if let Some(completed_at) = completed_at.as_deref() {
                validate_utc_timestamp(
                    completed_at,
                    "deletion.progressed completed_at must be an RFC 3339 UTC timestamp ending in Z",
                )?;
            }
            let revision = parse_positive_event_revision(
                revision,
                "deletion.progressed revision must be at least one",
            )?;
            Ok(EventBinding::EntityRevision(
                parse_event_resource_id(deletion_id)?,
                revision,
            ))
        }
        _ => Err(MutationError::InvalidMutation(
            "event type must be declared in contracts/events.yaml",
        )),
    }
}

fn parse_event_resource_id(value: String) -> Result<ResourceId, MutationError> {
    validate_contract_identifier(
        &value,
        "event entity id must match the contract identifier pattern",
    )?;
    ResourceId::parse(value).map_err(|_| {
        MutationError::InvalidMutation("event entity id must be a contract identifier")
    })
}

fn parse_positive_event_revision(
    value: u64,
    message: &'static str,
) -> Result<Revision, MutationError> {
    let revision = Revision::new(value).map_err(|_| MutationError::InvalidMutation(message))?;
    if revision == Revision::zero() {
        return Err(MutationError::InvalidMutation(message));
    }
    Ok(revision)
}

fn validate_positive_sqlite_int(value: u64, message: &'static str) -> Result<(), MutationError> {
    if value == 0 || value > i64::MAX as u64 {
        Err(MutationError::InvalidMutation(message))
    } else {
        Ok(())
    }
}

fn validate_non_negative_sqlite_int(
    value: u64,
    message: &'static str,
) -> Result<(), MutationError> {
    if value > i64::MAX as u64 {
        Err(MutationError::InvalidMutation(message))
    } else {
        Ok(())
    }
}

fn validate_runtime_slug(value: &str, message: &'static str) -> Result<(), MutationError> {
    let bytes = value.as_bytes();
    let valid = (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        });
    if valid {
        Ok(())
    } else {
        Err(MutationError::InvalidMutation(message))
    }
}

fn validate_tool_version(value: &str, message: &'static str) -> Result<(), MutationError> {
    let bytes = value.as_bytes();
    let valid = (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(MutationError::InvalidMutation(message))
    }
}

fn validate_sha256_hex(value: &str, message: &'static str) -> Result<(), MutationError> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(MutationError::InvalidMutation(message))
    }
}

fn validate_dotted_code(value: &str, message: &'static str) -> Result<(), MutationError> {
    let bytes = value.as_bytes();
    let valid = !bytes.is_empty()
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.')
        });
    if valid {
        Ok(())
    } else {
        Err(MutationError::InvalidMutation(message))
    }
}

fn validate_contract_identifier(value: &str, message: &'static str) -> Result<(), MutationError> {
    let Some((prefix, suffix)) = value.split_once('_') else {
        return Err(MutationError::InvalidMutation(message));
    };
    let valid_prefix = prefix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && prefix
            .chars()
            .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit());
    let valid_suffix = suffix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && suffix.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '.' | '_' | '-')
        });
    if valid_prefix && valid_suffix {
        Ok(())
    } else {
        Err(MutationError::InvalidMutation(message))
    }
}

/// Idempotent room-scoped resource creation.
#[derive(Debug, Clone)]
pub struct CreateResourceMutation {
    pub actor_principal_id: PrincipalId,
    pub operation: String,
    pub idempotency_key: IdempotencyKey,
    pub request_fingerprint: RequestFingerprint,
    pub room_id: RoomId,
    pub resource_id: ResourceId,
    /// Optional compare-and-swap guard against the current room revision.
    pub expected_room_revision: Option<Revision>,
    /// Compare-and-swap guard from a contract revision above SQLite's signed
    /// integer range. It is checked with the same precedence as
    /// [`Self::expected_room_revision`]: after idempotent replay and
    /// idempotency-key conflict resolution, and before any write.
    pub unmatchable_expected_room_revision: Option<u64>,
    /// Optional JSON pointer whose integer value is replaced, inside the
    /// serialized transaction, with this atomic batch's final room revision.
    pub final_room_revision_json_pointer: Option<String>,
    pub state_json: String,
    pub occurred_at: String,
    pub events: Vec<NewEvent>,
}

/// Conditional update of an existing room-scoped resource.
#[derive(Debug, Clone)]
pub struct UpdateResourceMutation {
    pub actor_principal_id: PrincipalId,
    pub room_id: RoomId,
    pub resource_id: ResourceId,
    /// Optional compare-and-swap guard against the current room revision.
    pub expected_room_revision: Option<Revision>,
    /// Optional JSON pointer whose integer value is replaced, inside the
    /// serialized transaction, with the final revision of the whole batch.
    pub final_room_revision_json_pointer: Option<String>,
    pub state_json: String,
    pub occurred_at: String,
    pub events: Vec<NewEvent>,
}

/// Stable committed result retained for idempotent replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationReceipt {
    resource_id: ResourceId,
    room_revision: Revision,
    entity_revision: Revision,
    first_event_sequence: i64,
    last_event_sequence: i64,
    occurred_at: String,
}

impl MutationReceipt {
    pub fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    pub const fn room_revision(&self) -> Revision {
        self.room_revision
    }

    pub const fn entity_revision(&self) -> Revision {
        self.entity_revision
    }

    pub const fn first_event_sequence(&self) -> i64 {
        self.first_event_sequence
    }

    pub const fn last_event_sequence(&self) -> i64 {
        self.last_event_sequence
    }

    pub fn occurred_at(&self) -> &str {
        &self.occurred_at
    }
}

/// Outcome of an idempotent create, including whether an old receipt was replayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateResourceOutcome {
    receipt: MutationReceipt,
    replayed: bool,
}

impl CreateResourceOutcome {
    pub const fn receipt(&self) -> &MutationReceipt {
        &self.receipt
    }

    pub const fn replayed(&self) -> bool {
        self.replayed
    }
}

/// Persisted resource state read after commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceState {
    state_json: String,
    revision: Revision,
}

impl ResourceState {
    pub fn state_json(&self) -> &str {
        &self.state_json
    }

    pub const fn revision(&self) -> Revision {
        self.revision
    }
}

/// One authorized room resource and its persisted state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomResourceState {
    resource_id: ResourceId,
    state_json: String,
    revision: Revision,
}

impl RoomResourceState {
    pub fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    pub fn state_json(&self) -> &str {
        &self.state_json
    }

    pub const fn revision(&self) -> Revision {
        self.revision
    }
}

/// Authoritative room metadata read after an authorization check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedRoomMetadata {
    room_id: RoomId,
    title: String,
    owner_principal_id: PrincipalId,
    created_at: String,
    revision: Revision,
    last_event_sequence: i64,
}

impl AuthorizedRoomMetadata {
    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn owner_principal_id(&self) -> &PrincipalId {
        &self.owner_principal_id
    }

    pub fn created_at(&self) -> &str {
        &self.created_at
    }

    pub const fn revision(&self) -> Revision {
        self.revision
    }

    pub const fn last_event_sequence(&self) -> i64 {
        self.last_event_sequence
    }
}

/// One authorized room participant captured with the room snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedRoomParticipant {
    principal_id: PrincipalId,
    kind: String,
    display_name: String,
    role: String,
    joined_at: String,
}

impl AuthorizedRoomParticipant {
    pub fn principal_id(&self) -> &PrincipalId {
        &self.principal_id
    }

    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn role(&self) -> &str {
        &self.role
    }

    pub fn joined_at(&self) -> &str {
        &self.joined_at
    }
}

/// Metadata, participants, and resources from one authorized SQLite snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedRoomSnapshot {
    metadata: AuthorizedRoomMetadata,
    participants: Vec<AuthorizedRoomParticipant>,
    resources: Vec<RoomResourceState>,
}

impl AuthorizedRoomSnapshot {
    pub fn metadata(&self) -> &AuthorizedRoomMetadata {
        &self.metadata
    }

    pub fn participants(&self) -> &[AuthorizedRoomParticipant] {
        &self.participants
    }

    pub fn resources(&self) -> &[RoomResourceState] {
        &self.resources
    }
}

/// Controlled durable-mutation failures.
#[derive(Debug)]
pub enum MutationError {
    Storage(sqlx::Error),
    Migration(MigrationError),
    InvalidMutation(&'static str),
    IdempotencyConflict,
    StaleRevision {
        expected: Revision,
        actual: Revision,
    },
    StaleRevisionAboveRange {
        expected: u64,
        actual: Revision,
    },
    ActorNotRoomMember,
    RoomNotFound,
    ResourceNotFound,
    ResourceRoomMismatch,
    RevisionExhausted,
    CorruptData(&'static str),
}

impl fmt::Display for MutationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => write!(formatter, "durable mutation storage error: {error}"),
            Self::Migration(error) => write!(formatter, "durable store migration error: {error}"),
            Self::InvalidMutation(message) => formatter.write_str(message),
            Self::IdempotencyConflict => {
                formatter.write_str("idempotency key was already used for a different request")
            }
            Self::StaleRevision { expected, actual } => write!(
                formatter,
                "stale room revision: expected {expected}, current revision is {actual}"
            ),
            Self::StaleRevisionAboveRange { expected, actual } => write!(
                formatter,
                "stale room revision: expected {expected}, current revision is {actual}"
            ),
            Self::ActorNotRoomMember => formatter.write_str("actor is not a room member"),
            Self::RoomNotFound => formatter.write_str("room does not exist"),
            Self::ResourceNotFound => formatter.write_str("resource does not exist"),
            Self::ResourceRoomMismatch => {
                formatter.write_str("resource does not belong to the requested room")
            }
            Self::RevisionExhausted => formatter.write_str("revision or event sequence exhausted"),
            Self::CorruptData(message) => {
                write!(formatter, "corrupt durable mutation data: {message}")
            }
        }
    }
}

impl std::error::Error for MutationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            Self::Migration(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for MutationError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<MigrationError> for MutationError {
    fn from(error: MigrationError) -> Self {
        Self::Migration(error)
    }
}

/// Whether the live publication sink accepted an outbox event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchPublishResult {
    Accepted,
    Retry,
}

/// Non-blocking sink called by the single durable event dispatcher.
pub trait CommittedEventPublisher: fmt::Debug + Send + Sync {
    fn publish_committed(&self, event: DurableEvent) -> DispatchPublishResult;

    /// Terminates active room streams when retained outbox history no longer
    /// contains the next sequence required by the durable dispatch cursor.
    fn reset_room(&self, room_id: &RoomId, reason: ReplayReset) -> DispatchPublishResult;
}

/// Cloneable store handle. `BEGIN IMMEDIATE` acquires SQLite's single-writer
/// lock before any read used for conflict decisions, including across handles.
#[derive(Debug, Clone)]
pub struct AtomicMutationStore {
    pool: SqlitePool,
    dispatcher: Option<EventDispatchHandle>,
}

/// Stored idempotency identity for a resource that still carries staged
/// progress state. Startup can reconstruct deterministic finalization from
/// these durable fields without trusting in-memory request state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedProgressRecord {
    pub resource_id: String,
    pub principal_id: String,
    pub room_id: String,
    pub idempotency_key: String,
    pub request_fingerprint: Vec<u8>,
}

impl AtomicMutationStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            dispatcher: None,
        }
    }

    pub fn with_dispatcher(pool: SqlitePool, dispatcher: EventDispatchHandle) -> Self {
        Self {
            pool,
            dispatcher: Some(dispatcher),
        }
    }

    /// Creates a lazy SQLite handle for a configured durable store path.
    /// Opening and schema validation remain fail-closed on first use.
    pub fn connect_lazy(path: impl AsRef<Path>) -> Self {
        Self::new(Self::lazy_pool(path))
    }

    /// Creates a lazy SQLite handle that wakes the shared durable dispatcher
    /// after each successful commit.
    pub fn connect_lazy_with_dispatcher(
        path: impl AsRef<Path>,
        dispatcher: EventDispatchHandle,
    ) -> Self {
        Self::with_dispatcher(Self::lazy_pool(path), dispatcher)
    }

    /// Returns the underlying SQLite connection pool.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    fn lazy_pool(path: impl AsRef<Path>) -> SqlitePool {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(false)
            .foreign_keys(true)
            .busy_timeout(crate::SQLITE_BUSY_TIMEOUT);
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_lazy_with(options)
    }

    /// Initializes a fresh store or confirms the current durable schema.
    /// Existing stores with pending upgrades fail closed until the application
    /// recovery orchestrator has retained a verified pre-upgrade backup.
    pub async fn initialize(&self) -> Result<(), MutationError> {
        let inspection = crate::migrations::inspect(&self.pool).await?;
        if inspection.version > 0 && inspection.version < crate::STORE_SCHEMA_VERSION {
            return Err(MigrationError::BackupRequired {
                found_version: inspection.version,
                target_version: crate::STORE_SCHEMA_VERSION,
            }
            .into());
        }
        if inspection.version == 0 {
            crate::migrations::migrate(&self.pool).await?;
        }
        let table_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema \
             WHERE type = 'table' \
               AND name IN ( \
                   'room_mutation_heads', \
                   'event_dispatch_cursors', \
                   'resource_states', \
                   'durable_events', \
                   'idempotency_records', \
                   'durable_event_retention_floors' \
               )",
        )
        .fetch_one(&self.pool)
        .await?;
        if table_count == 6 {
            Ok(())
        } else {
            Err(MutationError::CorruptData(
                "durable mutation schema is not initialized",
            ))
        }
    }

    /// Validates a create and returns its immutable replay receipt when one
    /// already exists. This read-only preflight never creates room heads,
    /// resources, events, or idempotency records.
    pub async fn preflight_create_resource(
        &self,
        mutation: &CreateResourceMutation,
    ) -> Result<Option<CreateResourceOutcome>, MutationError> {
        validate_create(mutation)?;
        let mut connection = self.pool.acquire().await?;
        ensure_room_exists(&mut connection, &mutation.room_id).await?;
        authorize_actor(
            &mut connection,
            &mutation.room_id,
            &mutation.actor_principal_id,
        )
        .await?;
        let stored = load_record(
            &mut connection,
            &mutation.actor_principal_id,
            &mutation.operation,
            &mutation.idempotency_key,
        )
        .await?;
        stored
            .map(|record| replayed_create_outcome(record, mutation))
            .transpose()
    }

    pub async fn create_resource(
        &self,
        mutation: CreateResourceMutation,
    ) -> Result<CreateResourceOutcome, MutationError> {
        validate_create(&mutation)?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = create_resource_in_transaction(&mut transaction, &mutation).await;
        let outcome = finish_transaction(transaction, result).await?;
        if !outcome.replayed() {
            if let Some(dispatcher) = &self.dispatcher {
                dispatcher.wake();
            }
        }
        Ok(outcome)
    }

    /// Reconciles an ordered create batch under one SQLite writer transaction.
    /// Authorization, idempotency replay/conflict checks, identifier availability,
    /// writes, events, and receipts either all succeed together or all roll back.
    pub async fn create_resources_atomically(
        &self,
        mutations: Vec<CreateResourceMutation>,
    ) -> Result<Vec<CreateResourceOutcome>, MutationError> {
        if mutations.is_empty() {
            return Err(MutationError::InvalidMutation(
                "atomic create batch must not be empty",
            ));
        }
        for mutation in &mutations {
            validate_create(mutation)?;
        }
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = create_resources_in_transaction(&mut transaction, &mutations).await;
        let outcomes = finish_transaction(transaction, result).await?;
        if outcomes.iter().any(|outcome| !outcome.replayed()) {
            if let Some(dispatcher) = &self.dispatcher {
                dispatcher.wake();
            }
        }
        Ok(outcomes)
    }

    /// Finalizes a staged resource by updating it and creating all linked
    /// resources in one writer transaction. If every linked create already has
    /// a matching idempotency receipt, the committed finalization is replayed
    /// without applying the update again.
    pub async fn finalize_staged_resource_atomically(
        &self,
        update: UpdateResourceMutation,
        creates: Vec<CreateResourceMutation>,
    ) -> Result<Revision, MutationError> {
        if creates.is_empty() {
            return Err(MutationError::InvalidMutation(
                "staged finalization create batch must not be empty",
            ));
        }
        validate_update(&update)?;
        for create in &creates {
            validate_create(create)?;
            if create.room_id != update.room_id
                || create.actor_principal_id != update.actor_principal_id
                || create.occurred_at != update.occurred_at
            {
                return Err(MutationError::InvalidMutation(
                    "staged finalization must share one room, actor, and capture timestamp",
                ));
            }
        }
        validate_atomic_create_batch(&creates)?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result =
            finalize_staged_resource_in_transaction(&mut transaction, update, &creates).await;
        let revision = finish_transaction(transaction, result).await?;
        if let Some(dispatcher) = &self.dispatcher {
            dispatcher.wake();
        }
        Ok(revision)
    }

    /// Atomically commits a lead idempotent create, optional updates to
    /// existing room resources, and trailing idempotent creates inside one
    /// serialized `BEGIN IMMEDIATE` SQLite transaction.
    ///
    /// Execution order ensures primary events on `lead_create` (for example
    /// `mandate.updated`) precede secondary supersession updates and linked
    /// artifact creates, while returning `(final_room_revision, replayed)`.
    /// When `updates` is non-empty, `trailing_creates` must be non-empty so the
    /// last idempotency receipt captures the batch's exact final room revision.
    pub async fn commit_creates_and_updates_atomically(
        &self,
        lead_create: CreateResourceMutation,
        updates: Vec<UpdateResourceMutation>,
        trailing_creates: Vec<CreateResourceMutation>,
    ) -> Result<(Revision, bool), MutationError> {
        if !updates.is_empty() && trailing_creates.is_empty() {
            return Err(MutationError::InvalidMutation(
                "atomic create-and-update batch with updates must include at least one trailing create",
            ));
        }
        validate_create(&lead_create)?;
        for create in &trailing_creates {
            validate_create(create)?;
            if create.expected_room_revision.is_some()
                || create.unmatchable_expected_room_revision.is_some()
            {
                return Err(MutationError::InvalidMutation(
                    "expected room revision guard must be placed only on the lead create",
                ));
            }
            if create.room_id != lead_create.room_id
                || create.actor_principal_id != lead_create.actor_principal_id
                || create.occurred_at != lead_create.occurred_at
            {
                return Err(MutationError::InvalidMutation(
                    "atomic create-and-update batch must share one room, actor, and capture timestamp",
                ));
            }
        }
        let mut all_creates = Vec::with_capacity(1 + trailing_creates.len());
        all_creates.push(lead_create);
        all_creates.extend(trailing_creates);
        validate_atomic_create_batch(&all_creates)?;

        let create_resource_ids: BTreeSet<&str> = all_creates
            .iter()
            .map(|create| create.resource_id.as_str())
            .collect();
        let mut all_event_ids: BTreeSet<&str> = all_creates
            .iter()
            .flat_map(|create| create.events.iter().map(|event| event.event_id.as_str()))
            .collect();
        let mut update_resource_ids = BTreeSet::new();
        for update in &updates {
            validate_update(update)?;
            if update.expected_room_revision.is_some() {
                return Err(MutationError::InvalidMutation(
                    "expected room revision guard must be placed only on the lead create",
                ));
            }
            if update.room_id != all_creates[0].room_id
                || update.actor_principal_id != all_creates[0].actor_principal_id
                || update.occurred_at != all_creates[0].occurred_at
            {
                return Err(MutationError::InvalidMutation(
                    "atomic create-and-update batch must share one room, actor, and capture timestamp",
                ));
            }
            if create_resource_ids.contains(update.resource_id.as_str()) {
                return Err(MutationError::InvalidMutation(
                    "atomic create-and-update batch cannot both create and update the same resource",
                ));
            }
            if !update_resource_ids.insert(update.resource_id.as_str()) {
                return Err(MutationError::InvalidMutation(
                    "atomic create-and-update batch contains a duplicate update resource id",
                ));
            }
            for event in &update.events {
                if !all_event_ids.insert(event.event_id.as_str()) {
                    return Err(MutationError::InvalidMutation(
                        "atomic create-and-update batch contains a duplicate event id",
                    ));
                }
            }
        }

        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result =
            commit_creates_and_updates_in_transaction(&mut transaction, all_creates, updates).await;
        let (revision, replayed) = finish_transaction(transaction, result).await?;
        if !replayed {
            if let Some(dispatcher) = &self.dispatcher {
                dispatcher.wake();
            }
        }
        Ok((revision, replayed))
    }

    pub async fn update_resource(
        &self,
        mutation: UpdateResourceMutation,
    ) -> Result<MutationReceipt, MutationError> {
        validate_update(&mutation)?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = update_resource_in_transaction(&mut transaction, &mutation).await;
        let receipt = finish_transaction(transaction, result).await?;
        if let Some(dispatcher) = &self.dispatcher {
            dispatcher.wake();
        }
        Ok(receipt)
    }

    pub async fn resource_state(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<ResourceState>, MutationError> {
        let row: Option<(String, i64)> = sqlx::query_as(
            "SELECT state_json, revision FROM resource_states WHERE resource_id = ?",
        )
        .bind(resource_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|(state_json, revision)| {
            Ok(ResourceState {
                state_json,
                revision: persisted_revision(revision)?,
            })
        })
        .transpose()
    }

    /// Lists durable staged-progress resources together with the idempotency
    /// identity that created them. Used for startup reconciliation of work
    /// whose request future was cancelled after committing staged progress.
    pub async fn staged_progress_records(
        &self,
        operation: &str,
        state_kind: &str,
    ) -> Result<Vec<StagedProgressRecord>, MutationError> {
        let rows: Vec<(String, String, String, String, Vec<u8>)> = sqlx::query_as(
            "SELECT r.id, i.principal_id, i.room_id, i.idempotency_key, i.request_fingerprint \
             FROM resources r \
             JOIN resource_states s ON s.resource_id = r.id \
             JOIN idempotency_records i ON i.resource_id = r.id AND i.operation = ? \
             WHERE r.room_id = i.room_id \
               AND json_valid(s.state_json) \
               AND json_extract(s.state_json, '$.kind') = ? \
             ORDER BY r.id, i.principal_id, i.idempotency_key",
        )
        .bind(operation)
        .bind(state_kind)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(resource_id, principal_id, room_id, idempotency_key, request_fingerprint)| {
                    StagedProgressRecord {
                        resource_id,
                        principal_id,
                        room_id,
                        idempotency_key,
                        request_fingerprint,
                    }
                },
            )
            .collect())
    }

    /// Returns the current room revision only after checking room visibility.
    pub async fn authorized_room_revision(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
    ) -> Result<Revision, MutationError> {
        let mut connection = self.pool.acquire().await?;
        ensure_room_exists(&mut connection, room_id).await?;
        authorize_actor(&mut connection, room_id, actor_principal_id).await?;
        let revision: Option<i64> =
            sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
                .bind(room_id.as_str())
                .fetch_optional(&mut *connection)
                .await?;
        revision.map_or(Ok(Revision::zero()), persisted_revision)
    }

    /// Reads room metadata, membership, and resources from one authorized
    /// SQLite read transaction so the revision/watermark and payloads share a
    /// single recovery cursor.
    pub async fn authorized_room_snapshot(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
    ) -> Result<AuthorizedRoomSnapshot, MutationError> {
        let mut transaction = self.pool.begin().await?;
        ensure_room_exists(&mut transaction, room_id).await?;
        authorize_actor(&mut transaction, room_id, actor_principal_id).await?;

        let (title, owner, created_at, revision, last_event_sequence): (
            String,
            String,
            String,
            Option<i64>,
            Option<i64>,
        ) = sqlx::query_as(
            "SELECT rooms.title, rooms.owner_principal_id, rooms.created_at, \
                    room_mutation_heads.revision, room_mutation_heads.last_event_sequence \
             FROM rooms \
             LEFT JOIN room_mutation_heads ON room_mutation_heads.room_id = rooms.id \
             WHERE rooms.id = ?",
        )
        .bind(room_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        let metadata = AuthorizedRoomMetadata {
            room_id: room_id.clone(),
            title,
            owner_principal_id: PrincipalId::parse(owner)
                .map_err(|_| MutationError::CorruptData("invalid room owner principal id"))?,
            created_at,
            revision: revision.map_or(Ok(Revision::zero()), persisted_revision)?,
            last_event_sequence: last_event_sequence.unwrap_or(0),
        };

        let participant_rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
            "SELECT principals.id, principals.kind, principals.display_name, \
                    room_members.role, principals.created_at \
             FROM room_members \
             JOIN principals ON principals.id = room_members.principal_id \
             WHERE room_members.room_id = ? \
             ORDER BY CASE room_members.role WHEN 'owner' THEN 0 ELSE 1 END, principals.id ASC",
        )
        .bind(room_id.as_str())
        .fetch_all(&mut *transaction)
        .await?;
        let participants = participant_rows
            .into_iter()
            .map(|(principal_id, kind, display_name, role, joined_at)| {
                if !matches!(kind.as_str(), "human" | "bot") {
                    return Err(MutationError::CorruptData("invalid participant kind"));
                }
                if !matches!(role.as_str(), "owner" | "member") {
                    return Err(MutationError::CorruptData("invalid participant role"));
                }
                Ok(AuthorizedRoomParticipant {
                    principal_id: PrincipalId::parse(principal_id)
                        .map_err(|_| MutationError::CorruptData("invalid participant id"))?,
                    kind,
                    display_name,
                    role,
                    joined_at,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        let resource_rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT resources.id, resource_states.state_json, resource_states.revision \
             FROM resources \
             JOIN resource_states ON resource_states.resource_id = resources.id \
             WHERE resources.room_id = ? \
             ORDER BY resources.id ASC",
        )
        .bind(room_id.as_str())
        .fetch_all(&mut *transaction)
        .await?;
        let resources = resource_rows
            .into_iter()
            .map(|(resource_id, state_json, revision)| {
                Ok::<RoomResourceState, MutationError>(RoomResourceState {
                    resource_id: ResourceId::parse(resource_id).map_err(|_| {
                        MutationError::CorruptData("invalid authorized resource id")
                    })?,
                    state_json,
                    revision: persisted_revision(revision)?,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit().await?;
        Ok(AuthorizedRoomSnapshot {
            metadata,
            participants,
            resources,
        })
    }

    /// Reads authoritative room metadata after checking room visibility.
    pub async fn authorized_room_metadata(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
    ) -> Result<AuthorizedRoomMetadata, MutationError> {
        let mut connection = self.pool.acquire().await?;
        ensure_room_exists(&mut connection, room_id).await?;
        authorize_actor(&mut connection, room_id, actor_principal_id).await?;
        let (title, owner, created_at, revision, last_event_sequence): (
            String,
            String,
            String,
            Option<i64>,
            Option<i64>,
        ) = sqlx::query_as(
            "SELECT rooms.title, rooms.owner_principal_id, rooms.created_at, \
                    room_mutation_heads.revision, room_mutation_heads.last_event_sequence \
             FROM rooms \
             LEFT JOIN room_mutation_heads ON room_mutation_heads.room_id = rooms.id \
             WHERE rooms.id = ?",
        )
        .bind(room_id.as_str())
        .fetch_one(&mut *connection)
        .await?;
        Ok(AuthorizedRoomMetadata {
            room_id: room_id.clone(),
            title,
            owner_principal_id: PrincipalId::parse(owner)
                .map_err(|_| MutationError::CorruptData("invalid room owner principal id"))?,
            created_at,
            revision: revision.map_or(Ok(Revision::zero()), persisted_revision)?,
            last_event_sequence: last_event_sequence.unwrap_or(0),
        })
    }

    /// Reads every persisted resource in an authorized room in stable id order.
    pub async fn authorized_room_resources(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
    ) -> Result<Vec<RoomResourceState>, MutationError> {
        let mut connection = self.pool.acquire().await?;
        ensure_room_exists(&mut connection, room_id).await?;
        authorize_actor(&mut connection, room_id, actor_principal_id).await?;
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT resources.id, resource_states.state_json, resource_states.revision \
             FROM resources \
             JOIN resource_states ON resource_states.resource_id = resources.id \
             WHERE resources.room_id = ? \
             ORDER BY resources.id ASC",
        )
        .bind(room_id.as_str())
        .fetch_all(&mut *connection)
        .await?;
        rows.into_iter()
            .map(|(resource_id, state_json, revision)| {
                Ok::<RoomResourceState, MutationError>(RoomResourceState {
                    resource_id: ResourceId::parse(resource_id).map_err(|_| {
                        MutationError::CorruptData("invalid authorized resource id")
                    })?,
                    state_json,
                    revision: persisted_revision(revision)?,
                })
            })
            .collect()
    }

    pub async fn room_revision(&self, room_id: &RoomId) -> Result<Revision, MutationError> {
        let revision: Option<i64> =
            sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
                .bind(room_id.as_str())
                .fetch_optional(&self.pool)
                .await?;
        revision.map_or(Ok(Revision::zero()), persisted_revision)
    }

    /// Returns a read handle over the same committed event log.
    pub fn event_store(&self) -> EventStore {
        EventStore::new(self.pool.clone())
    }

    pub async fn committed_events(
        &self,
        room_id: &RoomId,
        after_sequence: i64,
    ) -> Result<Vec<DurableEvent>, MutationError> {
        self.event_store()
            .committed_after(room_id, after_sequence)
            .await
            .map_err(|error| match error {
                EventStoreError::Storage(error) => MutationError::Storage(error),
                EventStoreError::InvalidCursor | EventStoreError::ReplayEventTooLarge => {
                    MutationError::InvalidMutation("event replay sequence must not be negative")
                }
                EventStoreError::CorruptData(message) => MutationError::CorruptData(message),
                EventStoreError::RoomNotFound | EventStoreError::Unauthorized => {
                    MutationError::CorruptData(
                        "unexpected authorization result in internal event read",
                    )
                }
            })
    }
}

fn validate_create(mutation: &CreateResourceMutation) -> Result<(), MutationError> {
    validate_envelope_identifiers(&mutation.room_id, &mutation.actor_principal_id)?;
    if mutation.operation.trim().is_empty() {
        return Err(MutationError::InvalidMutation(
            "idempotency operation must not be blank",
        ));
    }
    if mutation.expected_room_revision.is_some()
        && mutation.unmatchable_expected_room_revision.is_some()
    {
        return Err(MutationError::InvalidMutation(
            "create resource cannot carry two expected room revisions",
        ));
    }
    if mutation
        .unmatchable_expected_room_revision
        .is_some_and(|expected| expected <= i64::MAX as u64)
    {
        return Err(MutationError::InvalidMutation(
            "unmatchable expected room revision must exceed SQLite's integer range",
        ));
    }
    validate_mutation_body(
        &mutation.state_json,
        &mutation.occurred_at,
        &mutation.events,
    )?;
    validate_final_room_revision_binding(
        &mutation.state_json,
        mutation.final_room_revision_json_pointer.as_deref(),
    )?;
    let first_revision = Revision::new(1).map_err(|_| MutationError::RevisionExhausted)?;
    validate_event_bindings(
        &mutation.events,
        &mutation.resource_id,
        Some(first_revision),
    )
}

fn validate_update(mutation: &UpdateResourceMutation) -> Result<(), MutationError> {
    validate_envelope_identifiers(&mutation.room_id, &mutation.actor_principal_id)?;
    validate_mutation_body(
        &mutation.state_json,
        &mutation.occurred_at,
        &mutation.events,
    )?;
    validate_final_room_revision_binding(
        &mutation.state_json,
        mutation.final_room_revision_json_pointer.as_deref(),
    )?;
    validate_event_bindings(&mutation.events, &mutation.resource_id, None)
}

fn validate_envelope_identifiers(
    room_id: &RoomId,
    actor: &PrincipalId,
) -> Result<(), MutationError> {
    validate_contract_identifier(
        room_id.as_str(),
        "event envelope room_id must match the contract identifier pattern",
    )?;
    validate_contract_identifier(
        actor.as_str(),
        "event envelope actor_principal_id must match the contract identifier pattern",
    )
}

fn validate_mutation_body(
    state_json: &str,
    occurred_at: &str,
    events: &[NewEvent],
) -> Result<(), MutationError> {
    validate_json_object(state_json, "resource state must be a valid JSON object")?;
    validate_utc_timestamp(
        occurred_at,
        "mutation timestamp must be an RFC 3339 UTC timestamp ending in Z",
    )?;
    if events.is_empty() {
        return Err(MutationError::InvalidMutation(
            "durable mutation must emit at least one event",
        ));
    }
    Ok(())
}

fn validate_final_room_revision_binding(
    state_json: &str,
    pointer: Option<&str>,
) -> Result<(), MutationError> {
    let Some(pointer) = pointer else {
        return Ok(());
    };
    if !pointer.starts_with('/') {
        return Err(MutationError::InvalidMutation(
            "final room revision JSON pointer must be absolute",
        ));
    }
    let state: Value = serde_json::from_str(state_json).map_err(|_| {
        MutationError::InvalidMutation("resource state must be a valid JSON object")
    })?;
    if state.pointer(pointer).and_then(Value::as_u64).is_none() {
        return Err(MutationError::InvalidMutation(
            "final room revision JSON pointer must select an unsigned integer",
        ));
    }
    Ok(())
}

fn materialize_final_room_revision(
    state_json: &mut String,
    pointer: &mut Option<String>,
    revision: Revision,
) -> Result<(), MutationError> {
    let Some(pointer) = pointer.take() else {
        return Ok(());
    };
    let mut state: Value = serde_json::from_str(state_json).map_err(|_| {
        MutationError::InvalidMutation("resource state must be a valid JSON object")
    })?;
    let target = state
        .pointer_mut(&pointer)
        .ok_or(MutationError::InvalidMutation(
            "final room revision JSON pointer must select an unsigned integer",
        ))?;
    *target = Value::from(revision.get());
    *state_json = serde_json::to_string(&state)
        .map_err(|_| MutationError::CorruptData("cannot serialize bound resource state"))?;
    Ok(())
}

fn validate_event_bindings(
    events: &[NewEvent],
    resource_id: &ResourceId,
    entity_revision: Option<Revision>,
) -> Result<(), MutationError> {
    for event in events {
        event.validate_binding(resource_id, entity_revision)?;
    }
    Ok(())
}

fn validate_json_object(value: &str, message: &'static str) -> Result<(), MutationError> {
    match serde_json::from_str::<Value>(value) {
        Ok(Value::Object(_)) => Ok(()),
        Ok(_) | Err(_) => Err(MutationError::InvalidMutation(message)),
    }
}

fn validate_utc_timestamp(value: &str, message: &'static str) -> Result<(), MutationError> {
    if !has_canonical_utc_timestamp_shape(value) {
        return Err(MutationError::InvalidMutation(message));
    }
    let parsed =
        DateTime::parse_from_rfc3339(value).map_err(|_| MutationError::InvalidMutation(message))?;
    if parsed.offset().local_minus_utc() == 0 {
        Ok(())
    } else {
        Err(MutationError::InvalidMutation(message))
    }
}

pub(crate) fn has_canonical_utc_timestamp_shape(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[bytes.len() - 1] != b'Z'
    {
        return false;
    }
    let required_digits = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    if !required_digits
        .iter()
        .all(|&index| bytes[index].is_ascii_digit())
    {
        return false;
    }
    match bytes.len() {
        20 => bytes[19] == b'Z',
        _ => {
            bytes.len() >= 22
                && bytes[19] == b'.'
                && bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit)
        }
    }
}

fn replayed_create_outcome(
    stored: StoredIdempotencyRecord,
    mutation: &CreateResourceMutation,
) -> Result<CreateResourceOutcome, MutationError> {
    if stored.room_id != mutation.room_id.as_str()
        || stored.request_fingerprint != mutation.request_fingerprint.as_bytes().as_slice()
    {
        return Err(MutationError::IdempotencyConflict);
    }
    Ok(CreateResourceOutcome {
        receipt: MutationReceipt {
            resource_id: ResourceId::parse(stored.resource_id)
                .map_err(|_| MutationError::CorruptData("invalid replay resource id"))?,
            room_revision: persisted_revision(stored.room_revision)?,
            entity_revision: persisted_revision(stored.entity_revision)?,
            first_event_sequence: stored.first_event_sequence,
            last_event_sequence: stored.last_event_sequence,
            occurred_at: stored.created_at,
        },
        replayed: true,
    })
}

fn validate_atomic_create_batch(mutations: &[CreateResourceMutation]) -> Result<(), MutationError> {
    let captured_at = &mutations[0].occurred_at;
    let mut resource_ids = BTreeSet::new();
    let mut event_ids = BTreeSet::new();
    let mut idempotency_scopes = BTreeSet::new();
    for mutation in mutations {
        if mutation.occurred_at != *captured_at {
            return Err(MutationError::InvalidMutation(
                "atomic create batch must use one capture timestamp",
            ));
        }
        if !resource_ids.insert(mutation.resource_id.as_str()) {
            return Err(MutationError::InvalidMutation(
                "atomic create batch contains a duplicate resource id",
            ));
        }
        if !idempotency_scopes.insert((
            mutation.actor_principal_id.as_str(),
            mutation.operation.as_str(),
            mutation.idempotency_key.as_str(),
        )) {
            return Err(MutationError::InvalidMutation(
                "atomic create batch contains a duplicate idempotency scope",
            ));
        }
        for event in &mutation.events {
            if !event_ids.insert(event.event_id.as_str()) {
                return Err(MutationError::InvalidMutation(
                    "atomic create batch contains a duplicate event id",
                ));
            }
        }
    }
    Ok(())
}

fn validate_create_outcome(
    outcome: &CreateResourceOutcome,
    mutation: &CreateResourceMutation,
) -> Result<(), MutationError> {
    let receipt = outcome.receipt();
    if !outcome.replayed() && receipt.resource_id() != &mutation.resource_id {
        return Err(MutationError::CorruptData(
            "new create receipt has an unexpected resource id",
        ));
    }
    let event_count = receipt
        .last_event_sequence()
        .checked_sub(receipt.first_event_sequence())
        .and_then(|difference| difference.checked_add(1))
        .ok_or(MutationError::CorruptData(
            "create receipt has an invalid event range",
        ))?;
    if usize::try_from(event_count).ok() != Some(mutation.events.len()) {
        return Err(MutationError::CorruptData(
            "create receipt event range does not match the request",
        ));
    }
    Ok(())
}

async fn create_resources_in_transaction(
    transaction: &mut Transaction<'_, Sqlite>,
    mutations: &[CreateResourceMutation],
) -> Result<Vec<CreateResourceOutcome>, MutationError> {
    validate_atomic_create_batch(mutations)?;
    let replayed = {
        let connection = &mut **transaction;
        let mut replayed = Vec::with_capacity(mutations.len());
        let mut existing_timestamp: Option<String> = None;
        let mut missing_count = 0;
        for mutation in mutations {
            ensure_room_exists(connection, &mutation.room_id).await?;
            authorize_actor(connection, &mutation.room_id, &mutation.actor_principal_id).await?;
            let outcome = load_record(
                connection,
                &mutation.actor_principal_id,
                &mutation.operation,
                &mutation.idempotency_key,
            )
            .await?
            .map(|stored| replayed_create_outcome(stored, mutation))
            .transpose()?;
            if let Some(outcome) = &outcome {
                validate_create_outcome(outcome, mutation)?;
                let timestamp = outcome.receipt().occurred_at();
                match existing_timestamp.as_deref() {
                    Some(existing) if existing != timestamp => {
                        return Err(MutationError::InvalidMutation(
                            "atomic create batch replay receipts disagree on the capture timestamp",
                        ));
                    }
                    Some(_) => {}
                    None => existing_timestamp = Some(timestamp.to_string()),
                }
            } else {
                missing_count += 1;
            }
            replayed.push(outcome);
        }
        if missing_count > 0
            && existing_timestamp
                .as_deref()
                .is_some_and(|timestamp| timestamp != mutations[0].occurred_at)
        {
            return Err(MutationError::InvalidMutation(
                "partially committed atomic create batch has a different capture timestamp",
            ));
        }

        for (mutation, outcome) in mutations.iter().zip(&replayed) {
            if outcome.is_some() {
                continue;
            }
            let resource_exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE id = ?)")
                    .bind(mutation.resource_id.as_str())
                    .fetch_one(&mut *connection)
                    .await?;
            if resource_exists {
                return Err(MutationError::InvalidMutation(
                    "atomic create batch resource id already exists",
                ));
            }
            for event in &mutation.events {
                let event_exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM durable_events WHERE event_id = ?)",
                )
                .bind(event.event_id.as_str())
                .fetch_one(&mut *connection)
                .await?;
                if event_exists {
                    return Err(MutationError::InvalidMutation(
                        "atomic create batch event id already exists",
                    ));
                }
            }
        }
        replayed
    };

    let mut materialized = mutations.to_vec();
    {
        let connection = &mut **transaction;
        let mut missing_by_room = BTreeMap::<RoomId, usize>::new();
        for (mutation, outcome) in mutations.iter().zip(&replayed) {
            if outcome.is_none() {
                *missing_by_room.entry(mutation.room_id.clone()).or_default() += 1;
            }
        }
        let mut final_by_room = BTreeMap::new();
        for (room_id, missing_count) in missing_by_room {
            let (current_revision, _) = load_or_create_room_head(connection, &room_id).await?;
            final_by_room.insert(room_id, advance_revision(current_revision, missing_count)?);
        }
        for (mutation, outcome) in materialized.iter_mut().zip(&replayed) {
            if outcome.is_none() {
                let final_revision =
                    final_by_room
                        .get(&mutation.room_id)
                        .ok_or(MutationError::CorruptData(
                            "missing final room revision for atomic batch",
                        ))?;
                materialize_final_room_revision(
                    &mut mutation.state_json,
                    &mut mutation.final_room_revision_json_pointer,
                    *final_revision,
                )?;
            }
        }
    }

    let mut outcomes = Vec::with_capacity(materialized.len());
    for (mutation, replayed) in materialized.iter().zip(replayed) {
        let outcome = match replayed {
            Some(outcome) => outcome,
            None => create_resource_in_transaction(transaction, mutation).await?,
        };
        validate_create_outcome(&outcome, mutation)?;
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

async fn create_resource_in_transaction(
    transaction: &mut Transaction<'_, Sqlite>,
    mutation: &CreateResourceMutation,
) -> Result<CreateResourceOutcome, MutationError> {
    let connection = &mut **transaction;
    let (room_revision, last_event_sequence) =
        load_or_create_room_head(connection, &mutation.room_id).await?;
    authorize_actor(connection, &mutation.room_id, &mutation.actor_principal_id).await?;

    if let Some(stored) = load_record(
        connection,
        &mutation.actor_principal_id,
        &mutation.operation,
        &mutation.idempotency_key,
    )
    .await?
    {
        return replayed_create_outcome(stored, mutation);
    }

    if let Some(expected) = mutation.unmatchable_expected_room_revision {
        return Err(MutationError::StaleRevisionAboveRange {
            expected,
            actual: room_revision,
        });
    }
    ensure_expected_revision(mutation.expected_room_revision, room_revision)?;
    let next_room_revision = next_persisted_revision(room_revision)?;
    let entity_revision = Revision::new(1).map_err(|_| MutationError::RevisionExhausted)?;
    let state_json = if mutation.final_room_revision_json_pointer.is_some() {
        let mut materialized = mutation.clone();
        materialize_final_room_revision(
            &mut materialized.state_json,
            &mut materialized.final_room_revision_json_pointer,
            next_room_revision,
        )?;
        materialized.state_json
    } else {
        mutation.state_json.clone()
    };

    sqlx::query(
        "INSERT INTO resources (id, owner_principal_id, room_id, created_at) \
         VALUES (?, NULL, ?, ?)",
    )
    .bind(mutation.resource_id.as_str())
    .bind(mutation.room_id.as_str())
    .bind(&mutation.occurred_at)
    .execute(&mut *connection)
    .await?;

    sqlx::query(
        "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(mutation.resource_id.as_str())
    .bind(mutation.room_id.as_str())
    .bind(entity_revision.as_i64())
    .bind(&state_json)
    .bind(&mutation.occurred_at)
    .execute(&mut *connection)
    .await?;

    let (first_event_sequence, last_event_sequence) = append_events(
        connection,
        &mutation.room_id,
        &mutation.resource_id,
        entity_revision,
        &mutation.actor_principal_id,
        last_event_sequence,
        &mutation.events,
    )
    .await?;
    update_room_head(
        connection,
        &mutation.room_id,
        room_revision,
        last_event_sequence,
        next_room_revision,
    )
    .await?;
    insert_record(
        connection,
        NewIdempotencyRecord {
            principal_id: &mutation.actor_principal_id,
            room_id: &mutation.room_id,
            operation: &mutation.operation,
            key: &mutation.idempotency_key,
            request_fingerprint: &mutation.request_fingerprint,
            resource_id: mutation.resource_id.as_str(),
            room_revision: next_room_revision.as_i64(),
            entity_revision: entity_revision.as_i64(),
            first_event_sequence,
            last_event_sequence,
            created_at: &mutation.occurred_at,
        },
    )
    .await?;

    Ok(CreateResourceOutcome {
        receipt: MutationReceipt {
            resource_id: mutation.resource_id.clone(),
            room_revision: next_room_revision,
            entity_revision,
            first_event_sequence,
            last_event_sequence,
            occurred_at: mutation.occurred_at.clone(),
        },
        replayed: false,
    })
}

async fn finalize_staged_resource_in_transaction(
    transaction: &mut Transaction<'_, Sqlite>,
    mut update: UpdateResourceMutation,
    creates: &[CreateResourceMutation],
) -> Result<Revision, MutationError> {
    let connection = &mut **transaction;
    ensure_room_exists(connection, &update.room_id).await?;
    authorize_actor(connection, &update.room_id, &update.actor_principal_id).await?;

    let mut replayed = Vec::with_capacity(creates.len());
    for create in creates {
        let outcome = load_record(
            connection,
            &create.actor_principal_id,
            &create.operation,
            &create.idempotency_key,
        )
        .await?
        .map(|stored| replayed_create_outcome(stored, create))
        .transpose()?;
        if let Some(outcome) = &outcome {
            validate_create_outcome(outcome, create)?;
        }
        replayed.push(outcome);
    }
    let replay_count = replayed.iter().filter(|outcome| outcome.is_some()).count();
    if replay_count == creates.len() {
        return replayed
            .iter()
            .filter_map(Option::as_ref)
            .map(|outcome| outcome.receipt().room_revision())
            .max()
            .ok_or(MutationError::CorruptData(
                "staged finalization replay has no receipt",
            ));
    }
    if replay_count != 0 {
        return Err(MutationError::CorruptData(
            "staged finalization has a partially committed create batch",
        ));
    }

    let (current_revision, _) = load_or_create_room_head(connection, &update.room_id).await?;
    ensure_expected_revision(update.expected_room_revision, current_revision)?;
    let final_revision = advance_revision(current_revision, creates.len() + 1)?;
    materialize_final_room_revision(
        &mut update.state_json,
        &mut update.final_room_revision_json_pointer,
        final_revision,
    )?;
    let mut creates = creates.to_vec();
    for create in &mut creates {
        materialize_final_room_revision(
            &mut create.state_json,
            &mut create.final_room_revision_json_pointer,
            final_revision,
        )?;
    }
    update_resource_in_transaction(transaction, &update).await?;
    for create in &creates {
        let outcome = create_resource_in_transaction(transaction, create).await?;
        validate_create_outcome(&outcome, create)?;
    }
    Ok(final_revision)
}

async fn commit_creates_and_updates_in_transaction(
    transaction: &mut Transaction<'_, Sqlite>,
    mut creates: Vec<CreateResourceMutation>,
    mut updates: Vec<UpdateResourceMutation>,
) -> Result<(Revision, bool), MutationError> {
    let room_id = creates[0].room_id.clone();
    let actor_principal_id = creates[0].actor_principal_id.clone();

    let current_revision = {
        let connection = &mut **transaction;
        ensure_room_exists(connection, &room_id).await?;
        authorize_actor(connection, &room_id, &actor_principal_id).await?;

        let mut replayed = Vec::with_capacity(creates.len());
        let mut existing_timestamp: Option<String> = None;
        for create in &creates {
            let outcome = load_record(
                connection,
                &create.actor_principal_id,
                &create.operation,
                &create.idempotency_key,
            )
            .await?
            .map(|stored| replayed_create_outcome(stored, create))
            .transpose()?;
            if let Some(outcome) = &outcome {
                validate_create_outcome(outcome, create)?;
                let timestamp = outcome.receipt().occurred_at();
                match existing_timestamp.as_deref() {
                    Some(existing) if existing != timestamp => {
                        return Err(MutationError::InvalidMutation(
                            "atomic create-and-update replay receipts disagree on the capture timestamp",
                        ));
                    }
                    Some(_) => {}
                    None => existing_timestamp = Some(timestamp.to_string()),
                }
            }
            replayed.push(outcome);
        }

        let replay_count = replayed.iter().filter(|outcome| outcome.is_some()).count();
        if replay_count == creates.len() {
            let final_revision = replayed
                .iter()
                .filter_map(Option::as_ref)
                .map(|outcome| outcome.receipt().room_revision())
                .max()
                .ok_or(MutationError::CorruptData(
                    "atomic create-and-update replay has no receipt",
                ))?;
            return Ok((final_revision, true));
        }
        if replay_count != 0 {
            return Err(MutationError::CorruptData(
                "atomic create-and-update batch has a partially committed create batch",
            ));
        }

        let (current_revision, _) = load_or_create_room_head(connection, &room_id).await?;
        if let Some(expected) = creates[0].unmatchable_expected_room_revision {
            return Err(MutationError::StaleRevisionAboveRange {
                expected,
                actual: current_revision,
            });
        }
        ensure_expected_revision(creates[0].expected_room_revision, current_revision)?;

        for create in &creates {
            let resource_exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE id = ?)")
                    .bind(create.resource_id.as_str())
                    .fetch_one(&mut *connection)
                    .await?;
            if resource_exists {
                return Err(MutationError::InvalidMutation(
                    "atomic create-and-update resource id already exists",
                ));
            }
            for event in &create.events {
                let event_exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM durable_events WHERE event_id = ?)",
                )
                .bind(event.event_id.as_str())
                .fetch_one(&mut *connection)
                .await?;
                if event_exists {
                    return Err(MutationError::InvalidMutation(
                        "atomic create-and-update event id already exists",
                    ));
                }
            }
        }
        for update in &updates {
            for event in &update.events {
                let event_exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM durable_events WHERE event_id = ?)",
                )
                .bind(event.event_id.as_str())
                .fetch_one(&mut *connection)
                .await?;
                if event_exists {
                    return Err(MutationError::InvalidMutation(
                        "atomic create-and-update event id already exists",
                    ));
                }
            }
        }
        current_revision
    };

    let final_revision = advance_revision(current_revision, creates.len() + updates.len())?;
    for create in &mut creates {
        materialize_final_room_revision(
            &mut create.state_json,
            &mut create.final_room_revision_json_pointer,
            final_revision,
        )?;
    }
    for update in &mut updates {
        materialize_final_room_revision(
            &mut update.state_json,
            &mut update.final_room_revision_json_pointer,
            final_revision,
        )?;
    }

    let mut create_iter = creates.into_iter();
    let lead_create = create_iter
        .next()
        .ok_or(MutationError::CorruptData("missing lead create"))?;
    let lead_outcome = create_resource_in_transaction(transaction, &lead_create).await?;
    validate_create_outcome(&lead_outcome, &lead_create)?;

    for update in &updates {
        update_resource_in_transaction(transaction, update).await?;
    }

    for create in create_iter {
        let outcome = create_resource_in_transaction(transaction, &create).await?;
        validate_create_outcome(&outcome, &create)?;
    }

    Ok((final_revision, false))
}

async fn update_resource_in_transaction(
    transaction: &mut Transaction<'_, Sqlite>,
    mutation: &UpdateResourceMutation,
) -> Result<MutationReceipt, MutationError> {
    let connection = &mut **transaction;
    ensure_room_exists(connection, &mutation.room_id).await?;

    let state: Option<(Option<String>, i64)> = sqlx::query_as(
        "SELECT resources.room_id, resource_states.revision \
         FROM resources \
         JOIN resource_states ON resource_states.resource_id = resources.id \
         WHERE resources.id = ?",
    )
    .bind(mutation.resource_id.as_str())
    .fetch_optional(&mut *connection)
    .await?;
    let (authoritative_room_id, entity_revision) = match state {
        Some((Some(room_id), entity_revision)) => (
            RoomId::parse(room_id)
                .map_err(|_| MutationError::CorruptData("invalid authoritative room id"))?,
            entity_revision,
        ),
        Some((None, _)) => return Err(MutationError::ResourceRoomMismatch),
        None => {
            authorize_actor(connection, &mutation.room_id, &mutation.actor_principal_id).await?;
            return Err(MutationError::ResourceNotFound);
        }
    };
    authorize_actor(
        connection,
        &authoritative_room_id,
        &mutation.actor_principal_id,
    )
    .await?;
    if authoritative_room_id != mutation.room_id {
        return Err(MutationError::ResourceRoomMismatch);
    }

    let entity_revision = persisted_revision(entity_revision)?;
    let next_entity_revision = entity_revision
        .checked_next()
        .map_err(|_| MutationError::RevisionExhausted)?;
    validate_event_bindings(
        &mutation.events,
        &mutation.resource_id,
        Some(next_entity_revision),
    )?;
    let (room_revision, last_event_sequence) =
        load_or_create_room_head(connection, &mutation.room_id).await?;
    ensure_expected_revision(mutation.expected_room_revision, room_revision)?;
    let next_room_revision = next_persisted_revision(room_revision)?;
    let state_json = if mutation.final_room_revision_json_pointer.is_some() {
        let mut materialized = mutation.clone();
        materialize_final_room_revision(
            &mut materialized.state_json,
            &mut materialized.final_room_revision_json_pointer,
            next_room_revision,
        )?;
        materialized.state_json
    } else {
        mutation.state_json.clone()
    };

    let updated = sqlx::query(
        "UPDATE resource_states \
         SET revision = ?, state_json = ?, updated_at = ? \
         WHERE resource_id = ? AND revision = ?",
    )
    .bind(next_entity_revision.as_i64())
    .bind(&state_json)
    .bind(&mutation.occurred_at)
    .bind(mutation.resource_id.as_str())
    .bind(entity_revision.as_i64())
    .execute(&mut *connection)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(MutationError::CorruptData(
            "resource revision changed inside serialized transaction",
        ));
    }

    let (first_event_sequence, last_event_sequence) = append_events(
        connection,
        &mutation.room_id,
        &mutation.resource_id,
        next_entity_revision,
        &mutation.actor_principal_id,
        last_event_sequence,
        &mutation.events,
    )
    .await?;
    update_room_head(
        connection,
        &mutation.room_id,
        room_revision,
        last_event_sequence,
        next_room_revision,
    )
    .await?;

    Ok(MutationReceipt {
        resource_id: mutation.resource_id.clone(),
        room_revision: next_room_revision,
        entity_revision: next_entity_revision,
        first_event_sequence,
        last_event_sequence,
        occurred_at: mutation.occurred_at.clone(),
    })
}

async fn ensure_room_exists(
    connection: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(), MutationError> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ?)")
        .bind(room_id.as_str())
        .fetch_one(connection)
        .await?;
    if exists {
        Ok(())
    } else {
        Err(MutationError::RoomNotFound)
    }
}

async fn authorize_actor(
    connection: &mut SqliteConnection,
    room_id: &RoomId,
    actor: &PrincipalId,
) -> Result<(), MutationError> {
    let authorized: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ? \
         )",
    )
    .bind(room_id.as_str())
    .bind(actor.as_str())
    .fetch_one(connection)
    .await?;
    if authorized {
        Ok(())
    } else {
        Err(MutationError::ActorNotRoomMember)
    }
}

async fn load_or_create_room_head(
    connection: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(Revision, i64), MutationError> {
    sqlx::query(
        "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) \
         SELECT id, 0, 0 FROM rooms WHERE id = ? \
         ON CONFLICT(room_id) DO NOTHING",
    )
    .bind(room_id.as_str())
    .execute(&mut *connection)
    .await?;
    let head: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(connection)
    .await?;
    let (revision, last_event_sequence) = head.ok_or(MutationError::RoomNotFound)?;
    Ok((persisted_revision(revision)?, last_event_sequence))
}

fn ensure_expected_revision(
    expected: Option<Revision>,
    actual: Revision,
) -> Result<(), MutationError> {
    match expected {
        None => Ok(()),
        Some(expected) if expected == actual => Ok(()),
        Some(expected) => Err(MutationError::StaleRevision { expected, actual }),
    }
}

fn next_persisted_revision(revision: Revision) -> Result<Revision, MutationError> {
    revision
        .checked_next()
        .map_err(|_| MutationError::RevisionExhausted)
}

fn advance_revision(mut revision: Revision, increment: usize) -> Result<Revision, MutationError> {
    for _ in 0..increment {
        revision = next_persisted_revision(revision)?;
    }
    Ok(revision)
}

async fn append_events(
    connection: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &ResourceId,
    entity_revision: Revision,
    actor: &PrincipalId,
    prior_sequence: i64,
    events: &[NewEvent],
) -> Result<(i64, i64), MutationError> {
    validate_envelope_identifiers(room_id, actor)?;
    validate_event_bindings(events, resource_id, Some(entity_revision))?;
    let first_event_sequence = prior_sequence
        .checked_add(1)
        .ok_or(MutationError::RevisionExhausted)?;
    let mut sequence = prior_sequence;
    for event in events {
        sequence = sequence
            .checked_add(1)
            .ok_or(MutationError::RevisionExhausted)?;
        sqlx::query(
            "INSERT INTO durable_events ( \
                 event_id, room_id, room_sequence, event_type, entity_id, entity_revision, \
                 cause_kind, actor_principal_id, occurred_at, payload_json \
             ) VALUES (?, ?, ?, ?, ?, ?, 'mutation', ?, ?, ?)",
        )
        .bind(event.event_id.as_str())
        .bind(room_id.as_str())
        .bind(sequence)
        .bind(&event.event_type)
        .bind(resource_id.as_str())
        .bind(entity_revision.as_i64())
        .bind(actor.as_str())
        .bind(&event.occurred_at)
        .bind(&event.payload_json)
        .execute(&mut *connection)
        .await?;
    }
    Ok((first_event_sequence, sequence))
}

async fn update_room_head(
    connection: &mut SqliteConnection,
    room_id: &RoomId,
    old_revision: Revision,
    last_event_sequence: i64,
    new_revision: Revision,
) -> Result<(), MutationError> {
    let updated = sqlx::query(
        "UPDATE room_mutation_heads \
         SET revision = ?, last_event_sequence = ? \
         WHERE room_id = ? AND revision = ?",
    )
    .bind(new_revision.as_i64())
    .bind(last_event_sequence)
    .bind(room_id.as_str())
    .bind(old_revision.as_i64())
    .execute(connection)
    .await?;
    if updated.rows_affected() == 1 {
        Ok(())
    } else {
        Err(MutationError::CorruptData(
            "room revision changed inside serialized transaction",
        ))
    }
}

fn persisted_revision(value: i64) -> Result<Revision, MutationError> {
    Revision::from_i64(value).map_err(|_| MutationError::CorruptData("invalid revision"))
}

async fn finish_transaction<T>(
    transaction: Transaction<'_, Sqlite>,
    result: Result<T, MutationError>,
) -> Result<T, MutationError> {
    match result {
        Ok(value) => {
            transaction.commit().await?;
            Ok(value)
        }
        Err(error) => {
            transaction.rollback().await?;
            Err(error)
        }
    }
}
