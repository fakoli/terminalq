use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::dispatch::EventDispatchHandle;
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent, RoomResourceState,
    UpdateResourceMutation,
};

use crate::fixture::{NightWireSubmissionFixture, night_wire_submission_fixture};
use crate::night_wire::{
    DispatchSummary, DurableNightWireState, FilingProgress, NightWireSnapshot, RoomDescriptor,
    RoomSnapshot, SnapshotArtifact, SnapshotContribution, SnapshotCounts, SnapshotWatermark,
    SubmissionResult, SubmissionStatus,
};
use crate::night_wire_desk::{
    DeskSubmissionCommand, DeskSubmissionRecord, NightWireDeskRuntime,
    build_enriched_desk_snapshot, extract_mentioned_principal_ids,
    has_night_wire_desk_or_mandate_resources, load_visible_room_pins_for_snapshot,
};
use crate::night_wire_mandate::{
    MandateError, MandateUpdateCommand, MandateUpdateResult, MandateUpdateWithComparison,
};
use crate::synthetic::SyntheticError;

pub const NIGHT_WIRE_STARTER_PROMPT: &str =
    "Review the synthetic book against the mandate and highlight dissent.";
pub const UNSUPPORTED_SCOPE_EXPLANATION: &str = "The synthetic mode supports only the deterministic Night Wire demonstration prompt. It does not provide live market or trading analysis.";
const SUBMIT_OPERATION: &str = "night_wire.submit";
/// Schedules the gap between durable staged progress and finalization.
///
/// Production uses a bounded observation window so readers can see pending and
/// active progress before the completed snapshot lands. Tests may inject a
/// deterministic [`Notify`] gate so the interim observation is synchronized
/// without wall-clock sleeps.
#[derive(Debug, Clone)]
pub enum ProgressSchedule {
    ObservationWindow(std::time::Duration),
    Gate(Arc<tokio::sync::Notify>),
}

impl ProgressSchedule {
    async fn wait(&self) {
        match self {
            Self::ObservationWindow(window) => tokio::time::sleep(*window).await,
            Self::Gate(gate) => gate.notified().await,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionCommand {
    pub room_id: String,
    pub actor_principal_id: String,
    pub prompt: String,
    pub idempotency_key: String,
    pub expected_revision: Option<u64>,
}

/// Unified Night Wire submission command supporting both additive 5-agent desk
/// fields (`starter_id`, `addressed_principal_ids`) and legacy foundation prompts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedSubmissionCommand {
    pub room_id: String,
    pub actor_principal_id: String,
    pub prompt: String,
    pub idempotency_key: String,
    pub expected_revision: Option<u64>,
    pub starter_id: Option<String>,
    pub addressed_principal_ids: Option<Vec<String>>,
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
/// Construction validates the selected store against both configured mode
/// paths. The store and its mode root must be real paths, and the store must
/// not be a symlink, a hard link, or an alias of the live store.
#[derive(Debug, Clone)]
pub struct SyntheticSubmissionStore {
    store: AtomicMutationStore,
}

impl SyntheticSubmissionStore {
    pub fn from_isolated_paths(
        synthetic_path: impl AsRef<Path>,
        live_path: impl AsRef<Path>,
    ) -> Result<Self, SubmissionError> {
        Self::from_isolated_paths_with_optional_dispatcher(synthetic_path, live_path, None)
    }

    pub fn from_isolated_paths_with_dispatcher(
        synthetic_path: impl AsRef<Path>,
        live_path: impl AsRef<Path>,
        dispatcher: EventDispatchHandle,
    ) -> Result<Self, SubmissionError> {
        Self::from_isolated_paths_with_optional_dispatcher(
            synthetic_path,
            live_path,
            Some(dispatcher),
        )
    }

    /// Validates synthetic/live path isolation and wraps an already coordinated
    /// store handle without opening an uncoordinated SQLite pool.
    pub fn from_isolated_paths_with_store(
        synthetic_path: impl AsRef<Path>,
        live_path: impl AsRef<Path>,
        store: AtomicMutationStore,
    ) -> Result<Self, SubmissionError> {
        validate_isolated_paths(synthetic_path.as_ref(), live_path.as_ref())?;
        Ok(Self { store })
    }

    fn from_isolated_paths_with_optional_dispatcher(
        synthetic_path: impl AsRef<Path>,
        live_path: impl AsRef<Path>,
        dispatcher: Option<EventDispatchHandle>,
    ) -> Result<Self, SubmissionError> {
        let synthetic_path = synthetic_path.as_ref();
        validate_isolated_paths(synthetic_path, live_path.as_ref())?;

        let store = match dispatcher {
            Some(dispatcher) => {
                AtomicMutationStore::connect_lazy_with_dispatcher(synthetic_path, dispatcher)
            }
            None => AtomicMutationStore::connect_lazy(synthetic_path),
        };
        Ok(Self { store })
    }
}

fn validate_isolated_paths(synthetic_path: &Path, live_path: &Path) -> Result<(), SubmissionError> {
    if !is_mode_store_path(synthetic_path, "synthetic") || !is_mode_store_path(live_path, "live") {
        return Err(SubmissionError::SyntheticModeRequired);
    }

    let synthetic_root = validated_real_root(synthetic_path)?;
    let live_root = validated_real_root(live_path)?;
    if synthetic_root == live_root
        || synthetic_root.starts_with(&live_root)
        || live_root.starts_with(&synthetic_root)
    {
        return Err(SubmissionError::SyntheticModeRequired);
    }
    let synthetic_metadata = validated_store_metadata(synthetic_path, &synthetic_root)?;
    if let Ok(live_metadata) = std::fs::symlink_metadata(live_path) {
        validate_store_metadata(live_path, &live_root, &live_metadata)?;
        if same_file(&synthetic_metadata, &live_metadata)
            || std::fs::canonicalize(synthetic_path).ok() == std::fs::canonicalize(live_path).ok()
        {
            return Err(SubmissionError::SyntheticModeRequired);
        }
    }
    Ok(())
}

fn is_mode_store_path(path: &Path, mode: &str) -> bool {
    path.file_name() == Some(OsStr::new("store.sqlite3"))
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|component| component == OsStr::new(mode))
}

fn validated_real_root(store_path: &Path) -> Result<std::path::PathBuf, SubmissionError> {
    let root = store_path
        .parent()
        .ok_or(SubmissionError::SyntheticModeRequired)?;
    let metadata =
        std::fs::symlink_metadata(root).map_err(|_| SubmissionError::SyntheticModeRequired)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(SubmissionError::SyntheticModeRequired);
    }
    std::fs::canonicalize(root).map_err(|_| SubmissionError::SyntheticModeRequired)
}

fn validated_store_metadata(
    path: &Path,
    canonical_root: &Path,
) -> Result<std::fs::Metadata, SubmissionError> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|_| SubmissionError::SyntheticModeRequired)?;
    validate_store_metadata(path, canonical_root, &metadata)?;
    Ok(metadata)
}

fn validate_store_metadata(
    path: &Path,
    canonical_root: &Path,
    metadata: &std::fs::Metadata,
) -> Result<(), SubmissionError> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(SubmissionError::SyntheticModeRequired);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(SubmissionError::SyntheticModeRequired);
        }
    }
    let canonical =
        std::fs::canonicalize(path).map_err(|_| SubmissionError::SyntheticModeRequired)?;
    if canonical.parent() != Some(canonical_root) {
        return Err(SubmissionError::SyntheticModeRequired);
    }
    Ok(())
}

#[cfg(unix)]
fn same_file(left: &std::fs::Metadata, right: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    left.dev() == right.dev() && left.ino() == right.ino()
}

#[cfg(not(unix))]
fn same_file(_: &std::fs::Metadata, _: &std::fs::Metadata) -> bool {
    false
}

/// Executes the checked-in Night Wire script through one atomic durable batch.
#[derive(Debug, Clone)]
pub struct NightWireSubmissionService {
    store: AtomicMutationStore,
    progress_schedule: ProgressSchedule,
}

impl NightWireSubmissionService {
    pub fn new(store: SyntheticSubmissionStore) -> Self {
        Self {
            store: store.store,
            progress_schedule: ProgressSchedule::ObservationWindow(
                std::time::Duration::from_millis(100),
            ),
        }
    }

    /// Overrides the staged-to-final progress pause. Production callers keep
    /// [`Self::new`]; tests can use [`ProgressSchedule::Gate`] for deterministic
    /// observation ordering without a fixed sleep window.
    pub fn with_progress_schedule(
        store: SyntheticSubmissionStore,
        progress_schedule: ProgressSchedule,
    ) -> Self {
        Self {
            store: store.store,
            progress_schedule,
        }
    }

    pub const fn starter_prompt(&self) -> &'static str {
        NIGHT_WIRE_STARTER_PROMPT
    }

    /// Returns a 5-agent synthetic Night Wire desk runtime sharing this service's
    /// validated synthetic store.
    pub fn desk(&self) -> NightWireDeskRuntime {
        NightWireDeskRuntime::new(self.store.clone())
    }

    /// Opens a synthetic Night Wire desk room, seeding the initial balanced
    /// 5-agent desk state if absent, and returns the enriched [`RoomSnapshot`].
    pub async fn open_night_wire_desk(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<RoomSnapshot, SubmissionError> {
        self.desk().open_room(room_id, actor_principal_id).await
    }

    /// Executes a 5-agent Night Wire synthetic desk submission with starter routing,
    /// separated `@agent` addressing, and honest scope fallback.
    pub async fn submit_desk(
        &self,
        command: DeskSubmissionCommand,
    ) -> Result<SubmissionResult, SubmissionError> {
        self.desk().submit(command).await
    }

    /// Checks whether `room_id` exists and `actor_principal_id` is an authorized
    /// member without decoding room resource payloads or mutating state.
    pub async fn authorize_room_member(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<(), SubmissionError> {
        let parsed_room = RoomId::parse(room_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let parsed_actor =
            PrincipalId::parse(actor_principal_id).map_err(|_| SubmissionError::InvalidRequest)?;
        self.store
            .authorized_room_revision(&parsed_room, &parsed_actor)
            .await
            .map(|_| ())
            .map_err(map_mutation_error)
    }

    /// Routes a Night Wire submission deterministically between the 5-agent synthetic
    /// desk runtime (`terminalq_finance::match_synthetic_prompt` + explicit starter/addressing)
    /// and the legacy foundation submission path. Both paths share `SUBMIT_OPERATION`
    /// (`"night_wire.submit"`) with structurally disjoint request fingerprints so SQLite's
    /// `BEGIN IMMEDIATE` transaction enforces atomic cross-branch idempotency.
    pub async fn submit_routed(
        &self,
        command: RoutedSubmissionCommand,
    ) -> Result<SubmissionResult, SubmissionError> {
        // Validate command inputs before any authorization or idempotency lookup.
        let room_id =
            RoomId::parse(&command.room_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let actor_principal_id = PrincipalId::parse(&command.actor_principal_id)
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let _idempotency_key = IdempotencyKey::parse(&command.idempotency_key)
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let prompt_len = command.prompt.chars().count();
        if prompt_len == 0 || prompt_len > 4000 {
            return Err(SubmissionError::InvalidRequest);
        }
        if let Some(starter_id) = command.starter_id.as_deref() {
            terminalq_finance::ScenarioId::from_str(starter_id)
                .map_err(|_| SubmissionError::InvalidRequest)?;
        }
        if let Some(addressed) = command.addressed_principal_ids.as_deref() {
            let mut seen = BTreeSet::new();
            for principal_id in addressed {
                if !seen.insert(principal_id.as_str())
                    || !terminalq_finance::NightWireAgent::ALL
                        .iter()
                        .any(|agent| agent.principal_id() == principal_id)
                {
                    return Err(SubmissionError::InvalidRequest);
                }
            }
        }

        let has_addressed = command
            .addressed_principal_ids
            .as_deref()
            .is_some_and(|ids| !ids.is_empty());
        let is_desk_request = command.starter_id.is_some()
            || has_addressed
            || terminalq_finance::match_synthetic_prompt(&command.prompt).is_some()
            || !extract_mentioned_principal_ids(&command.prompt).is_empty();

        let fixture = night_wire_submission_fixture()?;
        let _actual_revision = self
            .store
            .authorized_room_revision(&room_id, &actor_principal_id)
            .await
            .map_err(map_mutation_error)?;
        if command.room_id != fixture.room_id {
            return Err(SubmissionError::RoomMismatch);
        }

        if is_desk_request {
            self.submit_desk(DeskSubmissionCommand {
                room_id: command.room_id,
                actor_principal_id: command.actor_principal_id,
                prompt: command.prompt,
                idempotency_key: command.idempotency_key,
                expected_revision: command.expected_revision,
                starter_id: command.starter_id,
                addressed_principal_ids: command.addressed_principal_ids.unwrap_or_default(),
            })
            .await
        } else {
            let normalized_prompt = normalize_prompt(&command.prompt);
            let is_legacy_supported = fixture
                .supported_prompts
                .iter()
                .any(|candidate| normalize_prompt(candidate) == normalized_prompt);
            let unsupported_explanation = if is_legacy_supported {
                None
            } else {
                let active_mandate = self
                    .desk()
                    .active_mandate_config(&room_id, &actor_principal_id)
                    .await?;
                Some(
                    terminalq_finance::build_scope_fallback(&command.prompt, active_mandate)
                        .scope_explanation,
                )
            };
            self.submit_inner(
                SubmissionCommand {
                    room_id: command.room_id,
                    actor_principal_id: command.actor_principal_id,
                    prompt: command.prompt,
                    idempotency_key: command.idempotency_key,
                    expected_revision: command.expected_revision,
                },
                unsupported_explanation,
            )
            .await
        }
    }

    /// Applies a versioned mandate update and scenario-aware non-destructive
    /// re-briefing on this service's synthetic store.
    pub async fn update_mandate(
        &self,
        command: MandateUpdateCommand,
    ) -> Result<MandateUpdateResult, MandateError> {
        self.desk().update_mandate(command).await
    }

    /// Applies a versioned mandate update and returns both the authoritative
    /// `MandateUpdateResult` and any server-computed `RebriefComparisonSummary` (`v(N-1) -> vN`).
    pub async fn update_mandate_with_comparison(
        &self,
        command: MandateUpdateCommand,
    ) -> Result<MandateUpdateWithComparison, MandateError> {
        self.desk().update_mandate_with_comparison(command).await
    }

    /// Returns all committed Night Wire desk submission records (including
    /// recorded `addressed_principal_ids`) in revision order.
    pub async fn desk_submission_records(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<Vec<DeskSubmissionRecord>, SubmissionError> {
        self.desk()
            .submission_records(room_id, actor_principal_id)
            .await
    }

    /// Always returns the enriched 5-agent Night Wire [`RoomSnapshot`] including
    /// preset participants and authoritative `starters[]`.
    pub async fn desk_room_snapshot(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<RoomSnapshot, SubmissionError> {
        self.desk().room_snapshot(room_id, actor_principal_id).await
    }

    pub async fn submit(
        &self,
        command: SubmissionCommand,
    ) -> Result<SubmissionResult, SubmissionError> {
        self.submit_inner(command, None).await
    }

    async fn submit_inner(
        &self,
        command: SubmissionCommand,
        unsupported_explanation: Option<String>,
    ) -> Result<SubmissionResult, SubmissionError> {
        let fixture = night_wire_submission_fixture()?;
        let room_id =
            RoomId::parse(&command.room_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let actor_principal_id = PrincipalId::parse(&command.actor_principal_id)
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let idempotency_key = IdempotencyKey::parse(&command.idempotency_key)
            .map_err(|_| SubmissionError::InvalidRequest)?;
        let _actual_revision = self
            .store
            .authorized_room_revision(&room_id, &actor_principal_id)
            .await
            .map_err(map_mutation_error)?;
        if command.room_id != fixture.room_id {
            return Err(SubmissionError::RoomMismatch);
        }
        let unmatchable_expected_revision = command
            .expected_revision
            .filter(|value| *value > i64::MAX as u64);
        let expected_revision = match command.expected_revision {
            Some(value) if value > i64::MAX as u64 => None,
            Some(value) => Some(Revision::new(value).map_err(|_| SubmissionError::InvalidRequest)?),
            None => None,
        };

        let normalized_prompt = normalize_prompt(&command.prompt);
        let fingerprint = request_fingerprint(&command, unsupported_explanation.is_some())?;
        let identifiers = SubmissionIdentifiers::new(
            &command.room_id,
            &command.actor_principal_id,
            &command.idempotency_key,
        );
        let supported = fixture
            .supported_prompts
            .iter()
            .any(|candidate| normalize_prompt(candidate) == normalized_prompt);
        let committed_revision = if supported {
            let (mut progress, final_update, linked_creates) = supported_stages(
                &fixture,
                &identifiers,
                &room_id,
                &actor_principal_id,
                &idempotency_key,
                &fingerprint,
                expected_revision,
            )?;
            progress.unmatchable_expected_room_revision = unmatchable_expected_revision;
            let progress_outcome = self
                .store
                .create_resource(progress)
                .await
                .map_err(map_mutation_error)?;
            if progress_outcome.replayed() {
                match self
                    .submission_result(
                        &command.room_id,
                        &command.actor_principal_id,
                        &identifiers.submission_id,
                    )
                    .await
                {
                    Ok(result) => return Ok(result),
                    Err(SubmissionError::SnapshotNotFound) => {}
                    Err(error) => return Err(error),
                }
            }

            // The progress events are durable before finalization begins. Wait
            // on the configured schedule so R013/SSE readers can observe
            // pending/active work in order before the completed snapshot lands.
            // Spawn finalization so dropping the request future (client
            // disconnect or timeout) cannot cancel the durable completion.
            let store = self.store.clone();
            let schedule = self.progress_schedule.clone();
            let finalization = tokio::spawn(async move {
                schedule.wait().await;
                store
                    .finalize_staged_resource_atomically(final_update, linked_creates)
                    .await
            });
            finalization
                .await
                .map_err(|error| {
                    SubmissionError::Script(format!(
                        "submission finalization task stopped unexpectedly: {error}"
                    ))
                })?
                .map_err(map_mutation_error)?
        } else {
            let mut unsupported = unsupported_request(
                &fixture,
                &identifiers,
                &room_id,
                &actor_principal_id,
                &idempotency_key,
                &fingerprint,
                expected_revision,
                unsupported_explanation.as_deref(),
            )?;
            unsupported.unmatchable_expected_room_revision = unmatchable_expected_revision;
            self.store
                .create_resource(unsupported)
                .await
                .map_err(map_mutation_error)?
                .receipt()
                .room_revision()
        };
        let result = self
            .submission_result(
                &command.room_id,
                &command.actor_principal_id,
                &identifiers.submission_id,
            )
            .await?;
        if result.revision != committed_revision.get() {
            return Err(SubmissionError::Script(
                "persisted submission revision does not match its final transaction receipt"
                    .to_string(),
            ));
        }
        Ok(result)
    }

    /// Finalizes durable staged progress whose original request disappeared
    /// before finalization (for example after a process crash or disconnect).
    /// Reconstruction uses only the persisted idempotency identity and fixture.
    pub async fn reconcile_orphaned_progress(&self) -> Result<usize, SubmissionError> {
        let fixture = night_wire_submission_fixture()?;
        let records = self
            .store
            .staged_progress_records(SUBMIT_OPERATION, "submission_progress")
            .await
            .map_err(map_mutation_error)?;
        let mut reconciled = 0;
        for record in records {
            if record.room_id != fixture.room_id {
                return Err(SubmissionError::Script(
                    "staged progress belongs to a non-scripted room".to_string(),
                ));
            }
            let room_id =
                RoomId::parse(&record.room_id).map_err(|_| SubmissionError::InvalidRequest)?;
            let actor_principal_id = PrincipalId::parse(&record.principal_id)
                .map_err(|_| SubmissionError::InvalidRequest)?;
            let idempotency_key = IdempotencyKey::parse(&record.idempotency_key)
                .map_err(|_| SubmissionError::InvalidRequest)?;
            let digest: [u8; 32] =
                record
                    .request_fingerprint
                    .as_slice()
                    .try_into()
                    .map_err(|_| {
                        SubmissionError::Script(
                            "staged progress request fingerprint has invalid length".to_string(),
                        )
                    })?;
            let fingerprint = RequestFingerprint::from_sha256(digest);
            let identifiers = SubmissionIdentifiers::new(
                &record.room_id,
                &record.principal_id,
                &record.idempotency_key,
            );
            if identifiers.submission_id != record.resource_id {
                return Err(SubmissionError::Script(
                    "staged progress resource identity does not match its idempotency scope"
                        .to_string(),
                ));
            }
            let (_progress, final_update, linked_creates) = supported_stages(
                &fixture,
                &identifiers,
                &room_id,
                &actor_principal_id,
                &idempotency_key,
                &fingerprint,
                None,
            )?;
            self.store
                .finalize_staged_resource_atomically(final_update, linked_creates)
                .await
                .map_err(map_mutation_error)?;
            reconciled += 1;
        }
        Ok(reconciled)
    }

    /// Reconstructs the authoritative room snapshot from one consistent store read.
    pub async fn room_snapshot(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<RoomSnapshot, SubmissionError> {
        let parsed_room = RoomId::parse(room_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let parsed_actor =
            PrincipalId::parse(actor_principal_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let stored = self
            .store
            .authorized_room_snapshot(&parsed_room, &parsed_actor)
            .await
            .map_err(map_mutation_error)?;
        if has_night_wire_desk_or_mandate_resources(stored.resources()) {
            let now_utc = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let pins = load_visible_room_pins_for_snapshot(
                &self.store,
                &parsed_room,
                &parsed_actor,
                &now_utc,
            )
            .await?;
            return build_enriched_desk_snapshot(&stored, pins);
        }
        let metadata = stored.metadata();
        let states = durable_states_from_resources(stored.resources())?;
        let mut results = states
            .iter()
            .filter_map(|(state, _)| match state {
                DurableNightWireState::Submission { result } => Some(result),
                _ => None,
            })
            .collect::<Vec<_>>();
        results.sort_by_key(|result| result.revision);
        let filed_snapshots = results
            .iter()
            .copied()
            .filter(|result| result.status == SubmissionStatus::Filed)
            .map(|result| snapshot_from_states(&states, &result.submission_id))
            .collect::<Result<Vec<_>, _>>()?;
        let latest_filing = states
            .iter()
            .filter_map(|(state, _)| match state {
                DurableNightWireState::Submission { result } => Some((
                    result.revision,
                    result.filing.clone(),
                    result.generated_at.clone(),
                )),
                DurableNightWireState::SubmissionProgress {
                    room_revision,
                    filing,
                } => Some((*room_revision, filing.clone(), filing.started_at.clone())),
                _ => None,
            })
            .max_by_key(|(revision, _, _)| *revision);

        let generated_at = latest_filing
            .as_ref()
            .map(|(_, _, generated_at)| generated_at.clone())
            .unwrap_or_else(|| metadata.created_at().to_string());
        let mut participants = stored
            .participants()
            .iter()
            .map(|participant| {
                json!({
                    "principal_id": participant.principal_id().as_str(),
                    "kind": participant.kind(),
                    "display_name": participant.display_name(),
                    "role": participant.role(),
                    "specialty": null,
                    "status": "active",
                    "joined_at": participant.joined_at(),
                })
            })
            .collect::<Vec<_>>();
        let mut participant_ids = participants
            .iter()
            .filter_map(|participant| participant["principal_id"].as_str().map(str::to_string))
            .collect::<BTreeSet<_>>();
        let mut contributions = filed_snapshots
            .iter()
            .flat_map(|snapshot| snapshot.contributions.iter().cloned())
            .collect::<Vec<_>>();
        contributions.sort_by_key(|contribution| contribution.order);
        for contribution in &contributions {
            if participant_ids.insert(contribution.author.principal_id.clone()) {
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
        for snapshot in &filed_snapshots {
            for dissent in &snapshot.verdict.dissent {
                let contributor = &dissent.contributor;
                if participant_ids.insert(contributor.principal_id.clone()) {
                    let mut participant = json!({
                        "principal_id": contributor.principal_id,
                        "kind": contributor.kind,
                        "display_name": contributor.display_name,
                        "role": if contributor.kind == "bot" { "bot" } else { "member" },
                        "specialty": null,
                        "status": "active",
                        "joined_at": snapshot.verdict.created_at,
                    });
                    if let Some(handle) = contributor.handle.as_ref() {
                        participant["handle"] = json!(handle);
                    }
                    participants.push(participant);
                }
            }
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
        let mut artifacts = Vec::with_capacity(filed_snapshots.len() * 2);
        let mut evidence = Vec::with_capacity(filed_snapshots.len());
        let mut dissent_items = 0;
        for snapshot in filed_snapshots {
            dissent_items += snapshot.verdict.dissent.len();
            artifacts.push(SnapshotArtifact::Briefing(snapshot.briefing));
            artifacts.push(SnapshotArtifact::Verdict(snapshot.verdict));
            evidence.extend(snapshot.evidence);
        }
        let evidence_items = evidence.len();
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
                captured_at: generated_at.clone(),
            },
            counts: SnapshotCounts {
                participants: participants.len(),
                human_participants,
                bot_participants,
                contributions: contribution_values.len(),
                messages,
                dispatches,
                syntheses,
                evidence_items,
                dissent_items,
            },
            participants,
            contributions: contribution_values,
            artifacts,
            evidence,
            filing: latest_filing.map(|(_, filing, _)| filing),
            generated_at,
            starters: None,
            thread_summaries: None,
            pins: None,
            rebrief_comparisons: None,
        })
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
        let states = self
            .durable_states_with_revisions(room_id, actor_principal_id)
            .await?;
        snapshot_from_states(&states, submission_id)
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
        Ok(self
            .durable_states_with_revisions(room_id, actor_principal_id)
            .await?
            .into_iter()
            .map(|(state, _)| state)
            .collect())
    }

    async fn durable_states_with_revisions(
        &self,
        room_id: &str,
        actor_principal_id: &str,
    ) -> Result<Vec<(DurableNightWireState, Revision)>, SubmissionError> {
        let room_id = RoomId::parse(room_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let actor_principal_id =
            PrincipalId::parse(actor_principal_id).map_err(|_| SubmissionError::InvalidRequest)?;
        let resources = self
            .store
            .authorized_room_resources(&room_id, &actor_principal_id)
            .await
            .map_err(map_mutation_error)?;
        durable_states_from_resources(&resources)
    }
}

fn durable_states_from_resources(
    resources: &[RoomResourceState],
) -> Result<Vec<(DurableNightWireState, Revision)>, SubmissionError> {
    let mut states = Vec::new();
    for resource in resources {
        let value: Value = serde_json::from_str(resource.state_json())
            .map_err(|error| SubmissionError::Script(error.to_string()))?;
        let Some(kind) = value.get("kind").and_then(Value::as_str) else {
            continue;
        };
        if !matches!(
            kind,
            "submission_progress" | "submission" | "dispatch" | "briefing" | "verdict"
        ) {
            continue;
        }
        let state = serde_json::from_value(value)
            .map_err(|error| SubmissionError::Script(error.to_string()))?;
        states.push((state, resource.revision()));
    }
    Ok(states)
}

fn snapshot_from_states(
    states: &[(DurableNightWireState, Revision)],
    submission_id: &str,
) -> Result<NightWireSnapshot, SubmissionError> {
    let result = states
        .iter()
        .find_map(|(state, _)| match state {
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
    for (state, _) in states {
        match state {
            DurableNightWireState::Dispatch {
                dispatch,
                contribution,
                evidence_ids,
            } if contribution_ids.contains(dispatch.contribution_id.as_str()) => {
                persisted_dispatches.push((
                    dispatch.clone(),
                    contribution.as_ref().clone(),
                    evidence_ids.clone(),
                ));
            }
            DurableNightWireState::Briefing {
                briefing: value,
                evidence: items,
            } if artifact_ids.contains(value.artifact_id.as_str()) => {
                set_once(&mut briefing, value.clone())?;
                set_once(&mut evidence, items.clone())?;
            }
            DurableNightWireState::Verdict { verdict: value }
                if artifact_ids.contains(value.artifact_id.as_str()) =>
            {
                set_once(&mut verdict, value.clone())?;
            }
            _ => {}
        }
    }
    let contributions = result
        .dispatches
        .iter()
        .map(|dispatch| {
            persisted_dispatches
                .iter()
                .find(|(persisted, _, _)| persisted.contribution_id == dispatch.contribution_id)
                .map(|(_, contribution, _)| contribution.clone())
                .ok_or(SubmissionError::SnapshotNotFound)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let snapshot = NightWireSnapshot {
        result,
        contributions,
        briefing: briefing.ok_or(SubmissionError::SnapshotNotFound)?,
        verdict: verdict.ok_or(SubmissionError::SnapshotNotFound)?,
        evidence: evidence.ok_or(SubmissionError::SnapshotNotFound)?,
    };
    validate_snapshot(&snapshot, &persisted_dispatches)?;
    Ok(snapshot)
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
fn supported_stages(
    fixture: &NightWireSubmissionFixture,
    identifiers: &SubmissionIdentifiers,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    idempotency_key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    expected_revision: Option<Revision>,
) -> Result<
    (
        CreateResourceMutation,
        UpdateResourceMutation,
        Vec<CreateResourceMutation>,
    ),
    SubmissionError,
> {
    let mut requests = supported_requests(
        fixture,
        identifiers,
        room_id,
        actor_principal_id,
        idempotency_key,
        fingerprint,
        expected_revision,
    )?;
    if requests.len() != 4 {
        return Err(SubmissionError::Script(
            "Night Wire staged fixture must contain four resources".to_string(),
        ));
    }
    let mut progress = requests.remove(0);
    let final_state = progress.state_json.clone();
    let mut active_events = Vec::new();
    let mut completion_events = Vec::new();
    for event in std::mem::take(&mut progress.events) {
        if active_events.len() < 2 {
            active_events.push(event);
        } else {
            completion_events.push(event);
        }
    }
    progress.events = active_events;
    progress.final_room_revision_json_pointer = Some("/room_revision".to_string());
    let mut filing: FilingProgress = serde_json::from_str(&final_state)
        .ok()
        .and_then(|state: Value| state.pointer("/result/filing").cloned())
        .and_then(|value| serde_json::from_value(value).ok())
        .ok_or_else(|| {
            SubmissionError::Script(
                "submission fixture is missing contract-shaped filing progress".to_string(),
            )
        })?;
    filing.completed_at = None;
    for (index, step) in filing.steps.iter_mut().enumerate() {
        if index == 0 {
            step.status = "active".to_string();
            step.completed_at = None;
        } else {
            step.status = "pending".to_string();
            step.started_at = None;
            step.completed_at = None;
        }
    }
    progress.state_json = json!({
        "kind": "submission_progress",
        "room_revision": 0,
        "filing": filing,
    })
    .to_string();

    let final_update = UpdateResourceMutation {
        actor_principal_id: actor_principal_id.clone(),
        room_id: room_id.clone(),
        resource_id: ResourceId::parse(&identifiers.submission_id)
            .map_err(|_| SubmissionError::InvalidRequest)?,
        expected_room_revision: None,
        final_room_revision_json_pointer: Some("/result/revision".to_string()),
        state_json: final_state,
        occurred_at: fixture.capture_timestamp.clone(),
        events: completion_events,
    };
    Ok((progress, final_update, requests))
}

#[allow(clippy::too_many_arguments)]
fn supported_requests(
    fixture: &NightWireSubmissionFixture,
    identifiers: &SubmissionIdentifiers,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    idempotency_key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    expected_revision: Option<Revision>,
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
                .clone_from(&json!(0));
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
        if resource_index == 1 {
            let event = resource.events.first().ok_or_else(|| {
                SubmissionError::Script(
                    "dispatch fixture is missing its creation event".to_string(),
                )
            })?;
            let mut payload = event.payload.clone();
            replace_identifiers(&mut payload, identifiers);
            let summary = payload
                .get("summary")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    SubmissionError::Script("dispatch event is missing its summary".to_string())
                })?;
            let evidence_ids = state.get("evidence_ids").cloned().ok_or_else(|| {
                SubmissionError::Script("dispatch state is missing evidence links".to_string())
            })?;
            let contribution = json!({
                "contribution_id": payload["contribution_id"],
                "room_id": room_id.as_str(),
                "order": payload["order"],
                "author": payload["author"],
                "kind": payload["contribution_kind"],
                "title": payload["title"],
                "summary": summary,
                "body": summary,
                "status": payload["status"],
                "stance": payload.get("stance").cloned().unwrap_or(Value::Null),
                "revision": 1,
                "created_at": event.occurred_at,
                "evidence_ids": evidence_ids,
                "linked_contribution_ids": [],
            });
            state
                .as_object_mut()
                .ok_or_else(|| {
                    SubmissionError::Script("dispatch state must be an object".to_string())
                })?
                .insert("contribution".to_string(), contribution);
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
            expected_room_revision: if resource_index == 0 {
                expected_revision
            } else {
                None
            },
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: (resource_index == 0)
                .then(|| "/result/revision".to_string()),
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
    expected_revision: Option<Revision>,
    explanation_override: Option<&str>,
) -> Result<CreateResourceMutation, SubmissionError> {
    let result = unsupported_result(fixture, identifiers, Revision::zero(), explanation_override);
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
        expected_room_revision: expected_revision,
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: Some("/result/revision".to_string()),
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
    routed_fallback: bool,
) -> Result<RequestFingerprint, SubmissionError> {
    let payload = if routed_fallback {
        json!({
            "room_id": command.room_id,
            "prompt": command.prompt,
            "expected_revision": command.expected_revision,
            "scope_mode": "night_wire_desk",
        })
    } else {
        json!({
            "room_id": command.room_id,
            "prompt": command.prompt,
            "expected_revision": command.expected_revision,
        })
    };
    let fingerprint =
        serde_json::to_vec(&payload).map_err(|error| SubmissionError::Script(error.to_string()))?;
    Ok(RequestFingerprint::from_bytes(fingerprint))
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
    explanation_override: Option<&str>,
) -> SubmissionResult {
    let explanation = explanation_override
        .unwrap_or(UNSUPPORTED_SCOPE_EXPLANATION)
        .to_string();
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
            starter_id: None,
            convened_ms: None,
        },
        dispatches: Vec::new(),
        artifact_ids: Vec::new(),
        lede: None,
        generated_at: fixture.capture_timestamp.clone(),
    }
}

fn validate_snapshot(
    snapshot: &NightWireSnapshot,
    persisted_dispatches: &[(DispatchSummary, SnapshotContribution, Vec<String>)],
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
        .map(|(dispatch, _, _)| dispatch)
        .collect::<Vec<_>>();
    let valid = persisted == snapshot.result.dispatches.iter().collect::<Vec<_>>()
        && persisted_dispatches
            .iter()
            .all(|(_, _, ids)| ids.iter().map(String::as_str).collect::<Vec<_>>() == evidence_ids)
        && persisted_dispatches
            .iter()
            .map(|(_, contribution, _)| contribution)
            .eq(snapshot.contributions.iter())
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
            item.evidence_ids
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
        MutationError::StaleRevisionAboveRange { expected, actual } => {
            SubmissionError::StaleRevision {
                expected,
                actual: actual.get(),
            }
        }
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
