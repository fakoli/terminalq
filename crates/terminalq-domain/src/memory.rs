//! Four-scope persistent memory domain invariants, explicit consent capture,
//! confirmation-status guards, scope-promotion guards and authorized recall
//! provenance.
//!
//! This module lives in `terminalq-domain` and uses only the Rust standard
//! library plus sibling domain modules (zero HTTP, SQLite, crypto or harness
//! dependencies). Conversation history, persistent four-scope memory
//! (`user_private`, `user_bot`, `room_shared`, `room_bot`) and transient
//! `run_local` execution context are modeled as strictly distinct types (R009).

use crate::bot::BotId;
use crate::bot_run::BotRunId;
use crate::identity::{Principal, PrincipalId, PrincipalKind};
use crate::ids::{EventId, Revision};
use crate::policy::{
    CallerIdentity, OperationKind, PolicyDenialReason, PolicyOutcome, PolicyService,
    ProtectedObject, ProtectedSurface, ResolvedCaller, RoomPolicyContext,
};
use crate::room::{ResourceId, RoomId};
use crate::room_policy::RoomKind;
use crate::validate_lowercase_identifier;
use std::collections::BTreeMap;
use std::fmt;

/// Maximum character length of a memory subject (matches OpenAPI `MemoryItem.subject`).
pub const MAX_MEMORY_SUBJECT_LEN: usize = 200;

/// Maximum character length of memory content (matches OpenAPI `MemoryItem.content`).
pub const MAX_MEMORY_CONTENT_LEN: usize = 4_000;

/// Maximum character length of a bot display name on a suggestion.
pub const MAX_PROPOSING_BOT_DISPLAY_NAME_LEN: usize = 120;

/// Maximum character length of a memory citation display label.
pub const MAX_CITATION_LABEL_LEN: usize = 160;

/// Maximum character length of a memory citation excerpt.
pub const MAX_CITATION_EXCERPT_LEN: usize = 500;

/// Maximum number of transient entries held in one `run_local` execution context.
pub const MAX_RUN_LOCAL_ENTRIES: usize = 64;

/// Maximum UTF-8 byte length of a single `run_local` value.
pub const MAX_RUN_LOCAL_VALUE_BYTES: usize = 4_096;

/// Neutral label returned to restricted readers so private memory labels and
/// subjects never leak (R012).
pub const RESTRICTED_CITATION_LABEL: &str = "Restricted memory";

/// Neutral redaction reason returned on restricted memory citations.
pub const RESTRICTED_CITATION_REASON: &str = "Caller is not authorized to inspect this memory";

fn is_blank(value: &str) -> bool {
    value.trim().is_empty()
}

fn validate_sqlite_timestamp(ts: u64) -> bool {
    ts <= i64::MAX as u64
}

fn validate_positive_revision(revision: Revision) -> bool {
    revision.get() >= 1
}

/// Distinguishes the three non-interchangeable memory/context resource classes (R009).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryResourceKind {
    /// Append-only room conversation history (not durable saved memory).
    ConversationHistory,
    /// Persistent four-scope saved memory governed by consent and scope rules.
    PersistentMemory,
    /// Ephemeral scratchpad bound strictly to a single `BotRunId`.
    RunLocalContext,
}

impl MemoryResourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConversationHistory => "conversation_history",
            Self::PersistentMemory => "persistent_memory",
            Self::RunLocalContext => "run_local",
        }
    }

    /// True only for persistent four-scope saved memory.
    pub const fn is_persistent_memory(self) -> bool {
        matches!(self, Self::PersistentMemory)
    }

    /// True only for resources that may be recalled across separate bot runs.
    pub const fn is_recallable_across_runs(self) -> bool {
        matches!(self, Self::PersistentMemory)
    }
}

impl fmt::Display for MemoryResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stable identifier of a persistent [`MemoryItem`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemoryId(String);

/// Error returned when a memory identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidMemoryId;

impl fmt::Display for InvalidMemoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "memory identifiers must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -",
        )
    }
}

impl std::error::Error for InvalidMemoryId {}

impl MemoryId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidMemoryId> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidMemoryId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Converts this validated memory identifier into a [`ResourceId`] for
    /// [`PolicyService`] object authorization.
    pub fn to_resource_id(&self) -> ResourceId {
        ResourceId::parse(&self.0).expect("validated MemoryId is always a valid ResourceId")
    }
}

impl fmt::Display for MemoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stable identifier of a bot-proposed [`MemorySuggestion`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemorySuggestionId(String);

/// Error returned when a memory suggestion identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidMemorySuggestionId;

impl fmt::Display for InvalidMemorySuggestionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "memory suggestion identifiers must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -",
        )
    }
}

impl std::error::Error for InvalidMemorySuggestionId {}

impl MemorySuggestionId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidMemorySuggestionId> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidMemorySuggestionId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MemorySuggestionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stable identifier of a [`MemoryCitationProjection`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemoryCitationId(String);

/// Error returned when a memory citation identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidMemoryCitationId;

impl fmt::Display for InvalidMemoryCitationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "memory citation identifiers must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -",
        )
    }
}

impl std::error::Error for InvalidMemoryCitationId {}

impl MemoryCitationId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidMemoryCitationId> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidMemoryCitationId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MemoryCitationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Monotonic positive version number of a persistent [`MemoryItem`] (`>= 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemoryVersion(u32);

/// Error returned when a memory version is zero or overflows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidMemoryVersion;

impl fmt::Display for InvalidMemoryVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("memory versions must be positive integers (>= 1)")
    }
}

impl std::error::Error for InvalidMemoryVersion {}

impl MemoryVersion {
    pub const fn initial() -> Self {
        Self(1)
    }

    pub fn new(value: u32) -> Result<Self, InvalidMemoryVersion> {
        if value == 0 {
            return Err(InvalidMemoryVersion);
        }
        Ok(Self(value))
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    pub fn checked_next(self) -> Result<Self, InvalidMemoryVersion> {
        self.0
            .checked_add(1)
            .ok_or(InvalidMemoryVersion)
            .and_then(Self::new)
    }
}

impl fmt::Display for MemoryVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Validated confidence score in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy)]
pub struct MemoryConfidence(f64);

/// Error returned when a confidence score is NaN, infinite, or outside `[0.0, 1.0]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidMemoryConfidence;

impl fmt::Display for InvalidMemoryConfidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("memory confidence must be a finite number in [0.0, 1.0]")
    }
}

impl std::error::Error for InvalidMemoryConfidence {}

impl MemoryConfidence {
    /// Maximum confidence (`1.0`), used as the default for explicit owner saves
    /// and owner corrections.
    pub const fn certain() -> Self {
        Self(1.0)
    }

    pub fn new(value: f64) -> Result<Self, InvalidMemoryConfidence> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(InvalidMemoryConfidence);
        }
        // Normalize -0.0 to +0.0 so bit-level equality is canonical.
        let normalized = if value == 0.0 { 0.0 } else { value };
        Ok(Self(normalized))
    }

    pub const fn get(self) -> f64 {
        self.0
    }
}

impl PartialEq for MemoryConfidence {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for MemoryConfidence {}

impl std::hash::Hash for MemoryConfidence {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl fmt::Display for MemoryConfidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Four-scope persistent memory boundary (R010).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MemoryScope {
    /// Private to the owning human principal; no room or bot binding.
    UserPrivate,
    /// Private to the owning human principal and one explicitly named bot.
    UserBot,
    /// Shared across authorized members of one room; no single-bot restriction.
    RoomShared,
    /// Scoped to one room and one explicitly named bot.
    RoomBot,
}

impl MemoryScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserPrivate => "user_private",
            Self::UserBot => "user_bot",
            Self::RoomShared => "room_shared",
            Self::RoomBot => "room_bot",
        }
    }

    pub const ALL: [Self; 4] = [
        Self::UserPrivate,
        Self::UserBot,
        Self::RoomShared,
        Self::RoomBot,
    ];

    /// True for private user-level scopes (`user_private`, `user_bot`).
    pub const fn is_private_scope(self) -> bool {
        matches!(self, Self::UserPrivate | Self::UserBot)
    }

    /// True for room-level shared scopes (`room_shared`, `room_bot`).
    pub const fn is_shared_scope(self) -> bool {
        matches!(self, Self::RoomShared | Self::RoomBot)
    }

    /// True when moving from `self` to `target` promotes private memory into
    /// a room-shared scope (`user_private`/`user_bot` -> `room_shared`/`room_bot`).
    pub const fn is_promotion_to_shared(self, target: Self) -> bool {
        self.is_private_scope() && target.is_shared_scope()
    }

    /// Default active visibility for a newly created memory in this scope.
    pub const fn default_visibility(self) -> MemoryVisibility {
        match self {
            Self::UserPrivate | Self::UserBot => MemoryVisibility::OwnerPrivate,
            Self::RoomShared | Self::RoomBot => MemoryVisibility::RoomShared,
        }
    }
}

impl fmt::Display for MemoryScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Visibility classification for memory items and citations (matches OpenAPI `ResourceVisibility`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryVisibility {
    OwnerPrivate,
    RoomShared,
    Restricted,
    Deleted,
}

impl MemoryVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnerPrivate => "owner_private",
            Self::RoomShared => "room_shared",
            Self::Restricted => "restricted",
            Self::Deleted => "deleted",
        }
    }
}

impl fmt::Display for MemoryVisibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Provenance capture mechanism (matches OpenAPI `MemoryCaptureMethod`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryCaptureMethod {
    ExplicitUserSave,
    AcceptedBotSuggestion,
    UserCorrection,
    BotInferred,
}

impl MemoryCaptureMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitUserSave => "explicit_user_save",
            Self::AcceptedBotSuggestion => "accepted_bot_suggestion",
            Self::UserCorrection => "user_correction",
            Self::BotInferred => "bot_inferred",
        }
    }

    /// True for capture methods backed by explicit owner action.
    pub const fn is_owner_confirmed_capture(self) -> bool {
        matches!(
            self,
            Self::ExplicitUserSave | Self::AcceptedBotSuggestion | Self::UserCorrection
        )
    }
}

impl fmt::Display for MemoryCaptureMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Distinguishes owner-confirmed facts from bot-inferred items (R011).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryConfirmationStatus {
    Confirmed,
    Inferred,
}

impl MemoryConfirmationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Inferred => "inferred",
        }
    }
}

impl fmt::Display for MemoryConfirmationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Authoritative lifecycle state of a saved [`MemoryItem`] (matches OpenAPI `MemoryLifecycleStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryLifecycleStatus {
    Active,
    Superseded,
    Excluded,
    Forgetting,
    Forgotten,
}

impl MemoryLifecycleStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Excluded => "excluded",
            Self::Forgetting => "forgetting",
            Self::Forgotten => "forgotten",
        }
    }

    pub const fn is_recallable(self) -> bool {
        matches!(self, Self::Active)
    }
}

impl fmt::Display for MemoryLifecycleStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Active room policy governing durable memory capture (matches OpenAPI `MemoryCaptureMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryCaptureMode {
    /// Durable memory capture disabled (default for temporary rooms).
    Disabled,
    /// Only explicit owner saves are permitted; bot suggestions and inferences are blocked.
    ExplicitOnly,
    /// Bots may propose pending "Remember this?" suggestions; inferred capture requires opt-in.
    SuggestOnly,
}

impl MemoryCaptureMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::ExplicitOnly => "explicit_only",
            Self::SuggestOnly => "suggest_only",
        }
    }
}

impl fmt::Display for MemoryCaptureMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Room-level capture and recall policy visible to participants before contributing (R009).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomMemoryCapturePolicy {
    room_id: RoomId,
    room_kind: RoomKind,
    capture_mode: MemoryCaptureMode,
    allow_bot_inferred: bool,
    memory_recall_enabled: bool,
    policy_version: Revision,
}

impl RoomMemoryCapturePolicy {
    /// Constructs a validated room memory capture policy.
    ///
    /// When `capture_mode` is `Disabled` or `ExplicitOnly`, `allow_bot_inferred`
    /// must be `false` (fail closed).
    pub fn new(
        room_id: RoomId,
        room_kind: RoomKind,
        capture_mode: MemoryCaptureMode,
        allow_bot_inferred: bool,
        memory_recall_enabled: bool,
        policy_version: Revision,
    ) -> Result<Self, MemoryError> {
        if !validate_positive_revision(policy_version) {
            return Err(MemoryError::InvalidPolicyVersion);
        }
        if allow_bot_inferred && capture_mode != MemoryCaptureMode::SuggestOnly {
            return Err(MemoryError::BotInferredRequiresSuggestMode);
        }
        Ok(Self {
            room_id,
            room_kind,
            capture_mode,
            allow_bot_inferred,
            memory_recall_enabled,
            policy_version,
        })
    }

    /// Default policy for a persistent room: `suggest_only`, bot-inferred disabled, recall enabled.
    pub fn default_for_persistent_room(
        room_id: RoomId,
        policy_version: Revision,
    ) -> Result<Self, MemoryError> {
        Self::new(
            room_id,
            RoomKind::Persistent,
            MemoryCaptureMode::SuggestOnly,
            false,
            true,
            policy_version,
        )
    }

    /// Default policy for a temporary room: durable capture disabled, recall disabled by default.
    pub fn default_for_temporary_room(
        room_id: RoomId,
        policy_version: Revision,
    ) -> Result<Self, MemoryError> {
        Self::new(
            room_id,
            RoomKind::Temporary,
            MemoryCaptureMode::Disabled,
            false,
            false,
            policy_version,
        )
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub const fn room_kind(&self) -> RoomKind {
        self.room_kind
    }

    pub const fn capture_mode(&self) -> MemoryCaptureMode {
        self.capture_mode
    }

    pub const fn allows_explicit_room_save(&self) -> bool {
        !matches!(self.capture_mode, MemoryCaptureMode::Disabled)
    }

    pub const fn allows_bot_suggestions(&self) -> bool {
        matches!(self.capture_mode, MemoryCaptureMode::SuggestOnly)
    }

    pub const fn allows_bot_inferred(&self) -> bool {
        matches!(self.capture_mode, MemoryCaptureMode::SuggestOnly) && self.allow_bot_inferred
    }

    pub const fn memory_recall_enabled(&self) -> bool {
        self.memory_recall_enabled
    }

    pub const fn policy_version(&self) -> Revision {
        self.policy_version
    }
}

/// Reference to a room conversation history entry (R009).
///
/// Strictly distinct from persistent [`MemoryItem`] and transient [`RunLocalContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationHistoryRef {
    room_id: RoomId,
    event_id: EventId,
    author_principal_id: PrincipalId,
    recorded_at: u64,
}

impl ConversationHistoryRef {
    pub fn new(
        room_id: RoomId,
        event_id: EventId,
        author_principal_id: PrincipalId,
        recorded_at: u64,
    ) -> Result<Self, MemoryError> {
        if !validate_sqlite_timestamp(recorded_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "recorded_at",
                value: recorded_at,
            });
        }
        Ok(Self {
            room_id,
            event_id,
            author_principal_id,
            recorded_at,
        })
    }

    pub const fn resource_kind(&self) -> MemoryResourceKind {
        MemoryResourceKind::ConversationHistory
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub fn event_id(&self) -> &EventId {
        &self.event_id
    }

    pub fn author_principal_id(&self) -> &PrincipalId {
        &self.author_principal_id
    }

    pub const fn recorded_at(&self) -> u64 {
        self.recorded_at
    }

    /// Converts the underlying event identifier into a [`ResourceId`] suitable
    /// for `origin_evidence_ref` when an owner explicitly saves or accepts a memory.
    pub fn to_origin_evidence_ref(&self) -> ResourceId {
        ResourceId::parse(self.event_id.as_str())
            .expect("validated EventId is always a valid ResourceId")
    }
}

/// Ephemeral execution context (`run_local`) bound strictly to a single [`BotRunId`] (R009).
///
/// Never persisted as durable memory and never readable by another execution run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLocalContext {
    run_id: BotRunId,
    acting_bot_id: BotId,
    initiating_user_id: PrincipalId,
    room_id: RoomId,
    created_at: u64,
    entries: BTreeMap<String, String>,
}

impl RunLocalContext {
    pub fn new(
        run_id: BotRunId,
        acting_bot_id: BotId,
        initiating_user: &Principal,
        room_id: RoomId,
        created_at: u64,
    ) -> Result<Self, MemoryError> {
        if initiating_user.kind() != PrincipalKind::Human {
            return Err(MemoryError::HumanOwnerRequired);
        }
        if !validate_sqlite_timestamp(created_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "created_at",
                value: created_at,
            });
        }
        Ok(Self {
            run_id,
            acting_bot_id,
            initiating_user_id: initiating_user.id().clone(),
            room_id,
            created_at,
            entries: BTreeMap::new(),
        })
    }

    pub const fn resource_kind(&self) -> MemoryResourceKind {
        MemoryResourceKind::RunLocalContext
    }

    pub fn run_id(&self) -> &BotRunId {
        &self.run_id
    }

    pub fn acting_bot_id(&self) -> &BotId {
        &self.acting_bot_id
    }

    pub fn initiating_user_id(&self) -> &PrincipalId {
        &self.initiating_user_id
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub const fn created_at(&self) -> u64 {
        self.created_at
    }

    /// Inserts or updates a bounded key/value pair only when `caller_run_id`
    /// matches this context's owning [`BotRunId`].
    pub fn put(
        &mut self,
        caller_run_id: &BotRunId,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<(), MemoryError> {
        if caller_run_id != &self.run_id {
            return Err(MemoryError::RunLocalIsolationViolation {
                context_run_id: self.run_id.clone(),
                caller_run_id: caller_run_id.clone(),
            });
        }
        let key = key.into();
        if !validate_lowercase_identifier(&key) {
            return Err(MemoryError::InvalidRunLocalKey);
        }
        let value = value.into();
        if value.len() > MAX_RUN_LOCAL_VALUE_BYTES {
            return Err(MemoryError::RunLocalValueTooLarge {
                len: value.len(),
                max: MAX_RUN_LOCAL_VALUE_BYTES,
            });
        }
        if !self.entries.contains_key(&key) && self.entries.len() >= MAX_RUN_LOCAL_ENTRIES {
            return Err(MemoryError::RunLocalCapacityExceeded {
                max: MAX_RUN_LOCAL_ENTRIES,
            });
        }
        self.entries.insert(key, value);
        Ok(())
    }

    /// Reads a transient entry only when `caller_run_id` matches this context's
    /// owning [`BotRunId`]. Cross-run reads fail closed.
    pub fn get(&self, caller_run_id: &BotRunId, key: &str) -> Result<Option<&str>, MemoryError> {
        if caller_run_id != &self.run_id {
            return Err(MemoryError::RunLocalIsolationViolation {
                context_run_id: self.run_id.clone(),
                caller_run_id: caller_run_id.clone(),
            });
        }
        Ok(self.entries.get(key).map(String::as_str))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Lifecycle status of a bot-proposed [`MemorySuggestion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemorySuggestionStatus {
    Pending,
    Accepted,
    Dismissed,
    Expired,
}

impl MemorySuggestionStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Dismissed => "dismissed",
            Self::Expired => "expired",
        }
    }
}

impl fmt::Display for MemorySuggestionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Domain errors returned when memory invariants, consent rules or scope guards fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    HumanOwnerRequired,
    OwnerAuthorizationRequired,
    BotCallerRequired,
    BotCannotCreateConfirmedMemory,
    BotCannotUpgradeConfirmationStatus,
    BotCannotPromoteScope {
        from: MemoryScope,
        to: MemoryScope,
    },
    BotCannotDecideSuggestion,
    BotCannotCorrectMemory,
    BotCannotMutateMemoryLifecycle,
    BotInferredRequiresSuggestMode,
    RoomCaptureDisabled {
        room_id: RoomId,
    },
    RoomPolicyRequiredForRoomScope,
    RoomContextRequiredForRoomScope,
    RoomPolicyMismatch {
        expected: RoomId,
        actual: RoomId,
    },
    BotSuggestionsDisabled {
        room_id: RoomId,
        mode: MemoryCaptureMode,
    },
    BotInferredCaptureDisallowed {
        room_id: RoomId,
    },
    OriginEvidenceRequired,
    ScopeBindingMismatch {
        scope: MemoryScope,
        has_room_id: bool,
        has_bot_id: bool,
    },
    VisibilityScopeMismatch {
        scope: MemoryScope,
        visibility: MemoryVisibility,
    },
    VisibilityLifecycleMismatch {
        status: MemoryLifecycleStatus,
        visibility: MemoryVisibility,
    },
    ExcludedLifecycleMismatch {
        status: MemoryLifecycleStatus,
        excluded_from_recall: bool,
    },
    CaptureConfirmationMismatch {
        capture_method: MemoryCaptureMethod,
        confirmation_status: MemoryConfirmationStatus,
    },
    BlankField {
        field: &'static str,
    },
    FieldTooLong {
        field: &'static str,
        len: usize,
        max: usize,
    },
    InvalidTimestamp {
        field: &'static str,
        value: u64,
    },
    UpdatedBeforeCreated {
        created_at: u64,
        updated_at: u64,
    },
    ExpiresNotAfterCreated {
        created_at: u64,
        expires_at: u64,
    },
    InvalidRevision,
    InvalidPolicyVersion,
    StaleRevision {
        expected: Revision,
        actual: Revision,
    },
    InvalidSupersession {
        reason: &'static str,
    },
    AlreadyConfirmed,
    MemoryNotActive {
        status: MemoryLifecycleStatus,
    },
    SuggestionNotPending {
        status: MemorySuggestionStatus,
    },
    SuggestionExpired {
        expires_at: u64,
        decided_at: u64,
    },
    OwnerNotRoomMember {
        owner: PrincipalId,
        room_id: RoomId,
    },
    InitiatingUserOwnerMismatch {
        expected_owner: PrincipalId,
        actual_initiating_user: PrincipalId,
    },
    ProposingBotMismatch {
        expected_bot: BotId,
        actual_bot: BotId,
    },
    RunLocalIsolationViolation {
        context_run_id: BotRunId,
        caller_run_id: BotRunId,
    },
    InvalidRunLocalKey,
    RunLocalValueTooLarge {
        len: usize,
        max: usize,
    },
    RunLocalCapacityExceeded {
        max: usize,
    },
    VersionOverflow,
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HumanOwnerRequired => f.write_str("memory owner must be a human principal"),
            Self::OwnerAuthorizationRequired => {
                f.write_str("explicit authorization from the owning human principal is required")
            }
            Self::BotCallerRequired => {
                f.write_str("bot attribution is required for bot-initiated memory proposals")
            }
            Self::BotCannotCreateConfirmedMemory => f.write_str(
                "bots cannot create confirmed persistent memory without explicit owner save or suggestion acceptance",
            ),
            Self::BotCannotUpgradeConfirmationStatus => f.write_str(
                "bots cannot upgrade inferred memory to confirmed status without owner authorization",
            ),
            Self::BotCannotPromoteScope { from, to } => write!(
                f,
                "bots cannot promote memory scope from {from} to {to} without explicit owner authorization"
            ),
            Self::BotCannotDecideSuggestion => {
                f.write_str("bots cannot accept or dismiss memory suggestions")
            }
            Self::BotCannotCorrectMemory => {
                f.write_str("bots cannot create confirmed corrections of persistent memory")
            }
            Self::BotCannotMutateMemoryLifecycle => {
                f.write_str("bots cannot exclude or forget persistent memory")
            }
            Self::BotInferredRequiresSuggestMode => {
                f.write_str("bot-inferred capture requires suggest_only room capture mode")
            }
            Self::RoomCaptureDisabled { room_id } => {
                write!(f, "durable memory capture is disabled for room {room_id}")
            }
            Self::RoomPolicyRequiredForRoomScope => {
                f.write_str("room capture policy is required for room-scoped memory operations")
            }
            Self::RoomContextRequiredForRoomScope => {
                f.write_str("room policy context is required to verify membership for room-scoped memory promotion")
            }
            Self::RoomPolicyMismatch { expected, actual } => {
                write!(
                    f,
                    "room capture policy is for {actual} but operation targets {expected}"
                )
            }
            Self::BotSuggestionsDisabled { room_id, mode } => write!(
                f,
                "bot memory suggestions are not permitted in room {room_id} under capture mode {mode}"
            ),
            Self::BotInferredCaptureDisallowed { room_id } => write!(
                f,
                "bot-inferred memory capture is not permitted by room policy for {room_id}"
            ),
            Self::OriginEvidenceRequired => {
                f.write_str("bot-proposed or bot-inferred memory requires an origin_evidence_ref")
            }
            Self::ScopeBindingMismatch {
                scope,
                has_room_id,
                has_bot_id,
            } => write!(
                f,
                "scope {scope} binding mismatch (has_room_id={has_room_id}, has_bot_id={has_bot_id})"
            ),
            Self::VisibilityScopeMismatch { scope, visibility } => write!(
                f,
                "visibility {visibility} is incompatible with memory scope {scope}"
            ),
            Self::VisibilityLifecycleMismatch { status, visibility } => write!(
                f,
                "visibility {visibility} is incompatible with lifecycle status {status}"
            ),
            Self::ExcludedLifecycleMismatch {
                status,
                excluded_from_recall,
            } => write!(
                f,
                "excluded_from_recall={excluded_from_recall} is incompatible with lifecycle status {status}"
            ),
            Self::CaptureConfirmationMismatch {
                capture_method,
                confirmation_status,
            } => write!(
                f,
                "capture_method {capture_method} is incompatible with confirmation_status {confirmation_status}"
            ),
            Self::BlankField { field } => write!(f, "field {field} must not be blank"),
            Self::FieldTooLong { field, len, max } => {
                write!(f, "field {field} length {len} exceeds maximum {max}")
            }
            Self::InvalidTimestamp { field, value } => {
                write!(
                    f,
                    "timestamp {field} ({value}) exceeds SQLite integer range"
                )
            }
            Self::UpdatedBeforeCreated {
                created_at,
                updated_at,
            } => write!(
                f,
                "updated_at ({updated_at}) cannot precede created_at ({created_at})"
            ),
            Self::ExpiresNotAfterCreated {
                created_at,
                expires_at,
            } => write!(
                f,
                "expires_at ({expires_at}) must be strictly after created_at ({created_at})"
            ),
            Self::InvalidRevision => f.write_str("memory revision must be >= 1"),
            Self::InvalidPolicyVersion => f.write_str("policy version must be >= 1"),
            Self::StaleRevision { expected, actual } => {
                write!(
                    f,
                    "stale revision: expected {expected} but current is {actual}"
                )
            }
            Self::InvalidSupersession { reason } => write!(f, "invalid supersession: {reason}"),
            Self::AlreadyConfirmed => f.write_str("memory item is already confirmed"),
            Self::MemoryNotActive { status } => {
                write!(
                    f,
                    "memory item must be active for this operation (current status: {status})"
                )
            }
            Self::SuggestionNotPending { status } => {
                write!(
                    f,
                    "memory suggestion must be pending to decide (current status: {status})"
                )
            }
            Self::SuggestionExpired {
                expires_at,
                decided_at,
            } => write!(
                f,
                "memory suggestion expired at {expires_at} before decision at {decided_at}"
            ),
            Self::OwnerNotRoomMember { owner, room_id } => {
                write!(f, "owner {owner} is not a member of room {room_id}")
            }
            Self::InitiatingUserOwnerMismatch {
                expected_owner,
                actual_initiating_user,
            } => write!(
                f,
                "bot initiating user {actual_initiating_user} does not match memory owner {expected_owner}"
            ),
            Self::ProposingBotMismatch {
                expected_bot,
                actual_bot,
            } => write!(
                f,
                "proposing bot {actual_bot} does not match scoped bot {expected_bot}"
            ),
            Self::RunLocalIsolationViolation {
                context_run_id,
                caller_run_id,
            } => write!(
                f,
                "run_local context belongs to {context_run_id} and cannot be accessed by {caller_run_id}"
            ),
            Self::InvalidRunLocalKey => f.write_str("run_local keys must be lowercase identifiers"),
            Self::RunLocalValueTooLarge { len, max } => {
                write!(f, "run_local value size {len} exceeds maximum {max} bytes")
            }
            Self::RunLocalCapacityExceeded { max } => {
                write!(f, "run_local context entry limit ({max}) exceeded")
            }
            Self::VersionOverflow => f.write_str("memory version overflow"),
        }
    }
}

impl std::error::Error for MemoryError {}

fn validate_text_field(
    field: &'static str,
    value: &str,
    max_len: usize,
) -> Result<(), MemoryError> {
    if is_blank(value) {
        return Err(MemoryError::BlankField { field });
    }
    let len = value.chars().count();
    if len > max_len {
        return Err(MemoryError::FieldTooLong {
            field,
            len,
            max: max_len,
        });
    }
    Ok(())
}

fn validate_scope_binding(
    scope: MemoryScope,
    room_id: Option<&RoomId>,
    bot_id: Option<&BotId>,
) -> Result<(), MemoryError> {
    let valid = match scope {
        MemoryScope::UserPrivate => room_id.is_none() && bot_id.is_none(),
        MemoryScope::UserBot => room_id.is_none() && bot_id.is_some(),
        MemoryScope::RoomShared => room_id.is_some() && bot_id.is_none(),
        MemoryScope::RoomBot => room_id.is_some() && bot_id.is_some(),
    };
    if !valid {
        return Err(MemoryError::ScopeBindingMismatch {
            scope,
            has_room_id: room_id.is_some(),
            has_bot_id: bot_id.is_some(),
        });
    }
    Ok(())
}

fn validate_visibility(
    scope: MemoryScope,
    visibility: MemoryVisibility,
    status: MemoryLifecycleStatus,
) -> Result<(), MemoryError> {
    if status == MemoryLifecycleStatus::Forgotten {
        if visibility != MemoryVisibility::Deleted {
            return Err(MemoryError::VisibilityLifecycleMismatch { status, visibility });
        }
        return Ok(());
    }
    if visibility == MemoryVisibility::Deleted && status != MemoryLifecycleStatus::Forgetting {
        return Err(MemoryError::VisibilityLifecycleMismatch { status, visibility });
    }
    let scope_ok = match scope {
        MemoryScope::UserPrivate | MemoryScope::UserBot => matches!(
            visibility,
            MemoryVisibility::OwnerPrivate
                | MemoryVisibility::Restricted
                | MemoryVisibility::Deleted
        ),
        MemoryScope::RoomShared | MemoryScope::RoomBot => matches!(
            visibility,
            MemoryVisibility::RoomShared | MemoryVisibility::Restricted | MemoryVisibility::Deleted
        ),
    };
    if !scope_ok {
        return Err(MemoryError::VisibilityScopeMismatch { scope, visibility });
    }
    Ok(())
}

/// Parameters for creating an explicit owner-saved persistent [`MemoryItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplicitMemorySaveRequest {
    pub memory_id: MemoryId,
    pub subject: String,
    pub content: String,
    pub scope: MemoryScope,
    pub room_id: Option<RoomId>,
    pub bot_id: Option<BotId>,
    pub visibility: Option<MemoryVisibility>,
    pub origin_evidence_ref: Option<ResourceId>,
    pub confidence: MemoryConfidence,
    pub policy_version: Revision,
    pub created_at: u64,
    pub expires_at: Option<u64>,
}

/// Parameters for a bot recording an `inferred` persistent [`MemoryItem`] when
/// explicitly permitted by [`RoomMemoryCapturePolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotInferredMemoryRequest {
    pub memory_id: MemoryId,
    pub owner_principal_id: PrincipalId,
    pub subject: String,
    pub content: String,
    pub scope: MemoryScope,
    pub room_id: Option<RoomId>,
    pub bot_id: Option<BotId>,
    pub origin_evidence_ref: ResourceId,
    pub confidence: MemoryConfidence,
    pub policy_version: Revision,
    pub created_at: u64,
    pub expires_at: Option<u64>,
}

/// Full field specification for validating/rehydrating a persisted [`MemoryItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryItemSpec {
    pub memory_id: MemoryId,
    pub owner_principal_id: PrincipalId,
    pub subject: String,
    pub content: String,
    pub scope: MemoryScope,
    pub room_id: Option<RoomId>,
    pub bot_id: Option<BotId>,
    pub visibility: MemoryVisibility,
    pub author_principal_id: PrincipalId,
    pub origin_evidence_ref: Option<ResourceId>,
    pub capture_method: MemoryCaptureMethod,
    pub created_at: u64,
    pub updated_at: u64,
    pub expires_at: Option<u64>,
    pub confidence: MemoryConfidence,
    pub confirmation_status: MemoryConfirmationStatus,
    pub status: MemoryLifecycleStatus,
    pub excluded_from_recall: bool,
    pub version: MemoryVersion,
    pub revision: Revision,
    pub policy_version: Revision,
    pub supersedes_memory_id: Option<MemoryId>,
    pub superseded_by_memory_id: Option<MemoryId>,
}

/// Request to promote or change the scope of an existing [`MemoryItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopePromotionRequest<'a> {
    pub target_scope: MemoryScope,
    pub target_room_id: Option<RoomId>,
    pub target_bot_id: Option<BotId>,
    pub target_visibility: Option<MemoryVisibility>,
    pub expected_revision: Revision,
    pub policy_version: Revision,
    pub updated_at: u64,
    pub target_room_context: Option<&'a RoomPolicyContext>,
    pub target_room_capture_policy: Option<&'a RoomMemoryCapturePolicy>,
}

/// Request to create a non-destructive corrected successor version of a [`MemoryItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryCorrectionRequest {
    pub new_memory_id: MemoryId,
    pub expected_revision: Revision,
    pub corrected_subject: Option<String>,
    pub corrected_content: String,
    pub origin_evidence_ref: Option<ResourceId>,
    pub expires_at: Option<u64>,
    pub policy_version: Revision,
    pub corrected_at: u64,
}

/// Persistent four-scope memory item with full provenance, confirmation status,
/// optimistic-concurrency revision and supersession lineage (R009, R010, R011).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryItem {
    memory_id: MemoryId,
    owner_principal_id: PrincipalId,
    subject: String,
    content: String,
    scope: MemoryScope,
    room_id: Option<RoomId>,
    bot_id: Option<BotId>,
    visibility: MemoryVisibility,
    author_principal_id: PrincipalId,
    origin_evidence_ref: Option<ResourceId>,
    capture_method: MemoryCaptureMethod,
    created_at: u64,
    updated_at: u64,
    expires_at: Option<u64>,
    confidence: MemoryConfidence,
    confirmation_status: MemoryConfirmationStatus,
    status: MemoryLifecycleStatus,
    excluded_from_recall: bool,
    version: MemoryVersion,
    revision: Revision,
    policy_version: Revision,
    supersedes_memory_id: Option<MemoryId>,
    superseded_by_memory_id: Option<MemoryId>,
}

impl MemoryItem {
    /// Validates and constructs a [`MemoryItem`] from a full [`MemoryItemSpec`],
    /// enforcing every structural invariant (useful for storage hydration and
    /// domain boundary checks).
    ///
    /// Note: `BotInferred` items that have been explicitly owner-confirmed via
    /// [`Self::confirm_inferred`] are permitted to carry
    /// `(BotInferred, Confirmed)` on hydration, while initial creation paths
    /// strictly enforce `Inferred`.
    pub fn from_spec(spec: MemoryItemSpec) -> Result<Self, MemoryError> {
        validate_text_field("subject", &spec.subject, MAX_MEMORY_SUBJECT_LEN)?;
        validate_text_field("content", &spec.content, MAX_MEMORY_CONTENT_LEN)?;
        validate_scope_binding(spec.scope, spec.room_id.as_ref(), spec.bot_id.as_ref())?;
        validate_visibility(spec.scope, spec.visibility, spec.status)?;

        // Explicit/accepted/corrected captures must always be Confirmed.
        if spec.capture_method.is_owner_confirmed_capture()
            && spec.confirmation_status != MemoryConfirmationStatus::Confirmed
        {
            return Err(MemoryError::CaptureConfirmationMismatch {
                capture_method: spec.capture_method,
                confirmation_status: spec.confirmation_status,
            });
        }
        if spec.capture_method == MemoryCaptureMethod::BotInferred
            && spec.origin_evidence_ref.is_none()
        {
            return Err(MemoryError::OriginEvidenceRequired);
        }

        if !validate_sqlite_timestamp(spec.created_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "created_at",
                value: spec.created_at,
            });
        }
        if !validate_sqlite_timestamp(spec.updated_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "updated_at",
                value: spec.updated_at,
            });
        }
        if spec.updated_at < spec.created_at {
            return Err(MemoryError::UpdatedBeforeCreated {
                created_at: spec.created_at,
                updated_at: spec.updated_at,
            });
        }
        if let Some(expires_at) = spec.expires_at {
            if !validate_sqlite_timestamp(expires_at) {
                return Err(MemoryError::InvalidTimestamp {
                    field: "expires_at",
                    value: expires_at,
                });
            }
            if expires_at <= spec.created_at {
                return Err(MemoryError::ExpiresNotAfterCreated {
                    created_at: spec.created_at,
                    expires_at,
                });
            }
        }
        if !validate_positive_revision(spec.revision) {
            return Err(MemoryError::InvalidRevision);
        }
        if !validate_positive_revision(spec.policy_version) {
            return Err(MemoryError::InvalidPolicyVersion);
        }

        // Supersession lineage invariants.
        if let Some(ref prev) = spec.supersedes_memory_id {
            if prev == &spec.memory_id {
                return Err(MemoryError::InvalidSupersession {
                    reason: "memory cannot supersede itself",
                });
            }
            if spec.version.get() < 2 {
                return Err(MemoryError::InvalidSupersession {
                    reason: "version 1 memory cannot carry supersedes_memory_id",
                });
            }
        } else if spec.version.get() > 1 {
            return Err(MemoryError::InvalidSupersession {
                reason: "version >= 2 memory must reference supersedes_memory_id",
            });
        }

        if let Some(ref next) = spec.superseded_by_memory_id {
            if next == &spec.memory_id {
                return Err(MemoryError::InvalidSupersession {
                    reason: "memory cannot be superseded by itself",
                });
            }
            if !matches!(
                spec.status,
                MemoryLifecycleStatus::Superseded
                    | MemoryLifecycleStatus::Forgetting
                    | MemoryLifecycleStatus::Forgotten
            ) {
                return Err(MemoryError::InvalidSupersession {
                    reason: "superseded_by_memory_id requires Superseded or Forgotten lifecycle status",
                });
            }
        } else if spec.status == MemoryLifecycleStatus::Superseded {
            return Err(MemoryError::InvalidSupersession {
                reason: "Superseded memory must reference superseded_by_memory_id",
            });
        }

        if (spec.status == MemoryLifecycleStatus::Active && spec.excluded_from_recall)
            || (matches!(
                spec.status,
                MemoryLifecycleStatus::Excluded | MemoryLifecycleStatus::Forgotten
            ) && !spec.excluded_from_recall)
        {
            return Err(MemoryError::ExcludedLifecycleMismatch {
                status: spec.status,
                excluded_from_recall: spec.excluded_from_recall,
            });
        }

        Ok(Self {
            memory_id: spec.memory_id,
            owner_principal_id: spec.owner_principal_id,
            subject: spec.subject,
            content: spec.content,
            scope: spec.scope,
            room_id: spec.room_id,
            bot_id: spec.bot_id,
            visibility: spec.visibility,
            author_principal_id: spec.author_principal_id,
            origin_evidence_ref: spec.origin_evidence_ref,
            capture_method: spec.capture_method,
            created_at: spec.created_at,
            updated_at: spec.updated_at,
            expires_at: spec.expires_at,
            confidence: spec.confidence,
            confirmation_status: spec.confirmation_status,
            status: spec.status,
            excluded_from_recall: spec.excluded_from_recall,
            version: spec.version,
            revision: spec.revision,
            policy_version: spec.policy_version,
            supersedes_memory_id: spec.supersedes_memory_id,
            superseded_by_memory_id: spec.superseded_by_memory_id,
        })
    }

    /// Creates a `confirmed` version-1 persistent memory via explicit owner save.
    ///
    /// Bots are unconditionally rejected (`BotCannotCreateConfirmedMemory`).
    /// For room-scoped saves (`room_shared`, `room_bot`), a matching
    /// [`RoomMemoryCapturePolicy`] must allow durable capture (disabled rooms,
    /// such as default temporary rooms, reject durable saves).
    pub fn create_explicit_save(
        caller: &CallerIdentity,
        request: ExplicitMemorySaveRequest,
        room_policy: Option<&RoomMemoryCapturePolicy>,
    ) -> Result<Self, MemoryError> {
        let owner = match caller {
            CallerIdentity::Human { principal, .. } => principal,
            CallerIdentity::Bot(_) => return Err(MemoryError::BotCannotCreateConfirmedMemory),
        };
        if owner.kind() != PrincipalKind::Human {
            return Err(MemoryError::HumanOwnerRequired);
        }
        validate_scope_binding(
            request.scope,
            request.room_id.as_ref(),
            request.bot_id.as_ref(),
        )?;

        if let Some(ref target_room) = request.room_id {
            let policy = room_policy.ok_or(MemoryError::RoomPolicyRequiredForRoomScope)?;
            if policy.room_id() != target_room {
                return Err(MemoryError::RoomPolicyMismatch {
                    expected: target_room.clone(),
                    actual: policy.room_id().clone(),
                });
            }
            if !policy.allows_explicit_room_save() {
                return Err(MemoryError::RoomCaptureDisabled {
                    room_id: target_room.clone(),
                });
            }
        }

        let visibility = request
            .visibility
            .unwrap_or_else(|| request.scope.default_visibility());

        Self::from_spec(MemoryItemSpec {
            memory_id: request.memory_id,
            owner_principal_id: owner.id().clone(),
            subject: request.subject,
            content: request.content,
            scope: request.scope,
            room_id: request.room_id,
            bot_id: request.bot_id,
            visibility,
            author_principal_id: owner.id().clone(),
            origin_evidence_ref: request.origin_evidence_ref,
            capture_method: MemoryCaptureMethod::ExplicitUserSave,
            created_at: request.created_at,
            updated_at: request.created_at,
            expires_at: request.expires_at,
            confidence: request.confidence,
            confirmation_status: MemoryConfirmationStatus::Confirmed,
            status: MemoryLifecycleStatus::Active,
            excluded_from_recall: false,
            version: MemoryVersion::initial(),
            revision: Revision::new(1).expect("1 fits Revision"),
            policy_version: request.policy_version,
            supersedes_memory_id: None,
            superseded_by_memory_id: None,
        })
    }

    /// Creates an `inferred` version-1 persistent memory proposed by a bot where
    /// the room capture policy explicitly permits bot-inferred capture (R009, R011).
    ///
    /// Always records `capture_method = BotInferred` and
    /// `confirmation_status = Inferred`; bots can never create `Confirmed` items.
    pub fn create_bot_inferred(
        caller: &CallerIdentity,
        request: BotInferredMemoryRequest,
        room_policy: &RoomMemoryCapturePolicy,
    ) -> Result<Self, MemoryError> {
        let attr = match caller {
            CallerIdentity::Bot(attr) => attr,
            CallerIdentity::Human { .. } => return Err(MemoryError::BotCallerRequired),
        };
        if attr.initiating_user().id() != &request.owner_principal_id {
            return Err(MemoryError::InitiatingUserOwnerMismatch {
                expected_owner: request.owner_principal_id,
                actual_initiating_user: attr.initiating_user().id().clone(),
            });
        }
        if room_policy.room_id() != attr.room_id() {
            return Err(MemoryError::RoomPolicyMismatch {
                expected: attr.room_id().clone(),
                actual: room_policy.room_id().clone(),
            });
        }
        if !room_policy.allows_bot_inferred() {
            return Err(MemoryError::BotInferredCaptureDisallowed {
                room_id: room_policy.room_id().clone(),
            });
        }
        validate_scope_binding(
            request.scope,
            request.room_id.as_ref(),
            request.bot_id.as_ref(),
        )?;
        if let Some(ref target_room) = request.room_id {
            if target_room != room_policy.room_id() {
                return Err(MemoryError::RoomPolicyMismatch {
                    expected: target_room.clone(),
                    actual: room_policy.room_id().clone(),
                });
            }
        }
        if let Some(ref scoped_bot) = request.bot_id {
            if scoped_bot != attr.acting_bot_id() {
                return Err(MemoryError::ProposingBotMismatch {
                    expected_bot: scoped_bot.clone(),
                    actual_bot: attr.acting_bot_id().clone(),
                });
            }
        }

        Self::from_spec(MemoryItemSpec {
            memory_id: request.memory_id,
            owner_principal_id: request.owner_principal_id,
            subject: request.subject,
            content: request.content,
            scope: request.scope,
            room_id: request.room_id,
            bot_id: request.bot_id,
            visibility: request.scope.default_visibility(),
            author_principal_id: attr.acting_bot_principal().id().clone(),
            origin_evidence_ref: Some(request.origin_evidence_ref),
            capture_method: MemoryCaptureMethod::BotInferred,
            created_at: request.created_at,
            updated_at: request.created_at,
            expires_at: request.expires_at,
            confidence: request.confidence,
            confirmation_status: MemoryConfirmationStatus::Inferred,
            status: MemoryLifecycleStatus::Active,
            excluded_from_recall: false,
            version: MemoryVersion::initial(),
            revision: Revision::new(1).expect("1 fits Revision"),
            policy_version: request.policy_version,
            supersedes_memory_id: None,
            superseded_by_memory_id: None,
        })
    }

    /// Upgrades an `inferred` memory item to `confirmed` status (R011).
    ///
    /// Bots are unconditionally rejected (`BotCannotUpgradeConfirmationStatus`);
    /// non-owner humans are rejected (`OwnerAuthorizationRequired`).
    pub fn confirm_inferred(
        &self,
        caller: &CallerIdentity,
        expected_revision: Revision,
        updated_at: u64,
    ) -> Result<Self, MemoryError> {
        match caller {
            CallerIdentity::Bot(_) => return Err(MemoryError::BotCannotUpgradeConfirmationStatus),
            CallerIdentity::Human { principal, .. } => {
                if principal.id() != &self.owner_principal_id {
                    return Err(MemoryError::OwnerAuthorizationRequired);
                }
            }
        }
        if self.status != MemoryLifecycleStatus::Active {
            return Err(MemoryError::MemoryNotActive {
                status: self.status,
            });
        }
        if self.revision != expected_revision {
            return Err(MemoryError::StaleRevision {
                expected: expected_revision,
                actual: self.revision,
            });
        }
        if self.confirmation_status == MemoryConfirmationStatus::Confirmed {
            return Err(MemoryError::AlreadyConfirmed);
        }
        if !validate_sqlite_timestamp(updated_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "updated_at",
                value: updated_at,
            });
        }
        if updated_at < self.updated_at {
            return Err(MemoryError::UpdatedBeforeCreated {
                created_at: self.updated_at,
                updated_at,
            });
        }

        let mut next = self.clone();
        next.confirmation_status = MemoryConfirmationStatus::Confirmed;
        next.revision = self
            .revision
            .checked_next()
            .map_err(|_| MemoryError::InvalidRevision)?;
        next.updated_at = updated_at;
        Ok(next)
    }

    /// Changes or promotes the scope of a persistent memory item (R011).
    ///
    /// Bots are unconditionally rejected (`BotCannotPromoteScope`), specifically
    /// blocking any promotion from `user_private`/`user_bot` to
    /// `room_shared`/`room_bot` (or any other bot-initiated scope mutation).
    /// Only the owning human principal may authorize scope promotion.
    pub fn promote_scope(
        &self,
        caller: &CallerIdentity,
        request: ScopePromotionRequest<'_>,
    ) -> Result<Self, MemoryError> {
        match caller {
            CallerIdentity::Bot(_) => {
                return Err(MemoryError::BotCannotPromoteScope {
                    from: self.scope,
                    to: request.target_scope,
                });
            }
            CallerIdentity::Human { principal, .. } => {
                if principal.id() != &self.owner_principal_id {
                    return Err(MemoryError::OwnerAuthorizationRequired);
                }
            }
        }
        if self.status != MemoryLifecycleStatus::Active {
            return Err(MemoryError::MemoryNotActive {
                status: self.status,
            });
        }
        if self.revision != request.expected_revision {
            return Err(MemoryError::StaleRevision {
                expected: request.expected_revision,
                actual: self.revision,
            });
        }
        if !validate_positive_revision(request.policy_version) {
            return Err(MemoryError::InvalidPolicyVersion);
        }
        if !validate_sqlite_timestamp(request.updated_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "updated_at",
                value: request.updated_at,
            });
        }
        if request.updated_at < self.updated_at {
            return Err(MemoryError::UpdatedBeforeCreated {
                created_at: self.updated_at,
                updated_at: request.updated_at,
            });
        }

        validate_scope_binding(
            request.target_scope,
            request.target_room_id.as_ref(),
            request.target_bot_id.as_ref(),
        )?;

        if let Some(ref target_room_id) = request.target_room_id {
            let capture_policy = request
                .target_room_capture_policy
                .ok_or(MemoryError::RoomPolicyRequiredForRoomScope)?;
            if capture_policy.room_id() != target_room_id {
                return Err(MemoryError::RoomPolicyMismatch {
                    expected: target_room_id.clone(),
                    actual: capture_policy.room_id().clone(),
                });
            }
            if !capture_policy.allows_explicit_room_save() {
                return Err(MemoryError::RoomCaptureDisabled {
                    room_id: target_room_id.clone(),
                });
            }
            let room_ctx = request
                .target_room_context
                .ok_or(MemoryError::RoomContextRequiredForRoomScope)?;
            if room_ctx.room().id() != target_room_id {
                return Err(MemoryError::RoomPolicyMismatch {
                    expected: target_room_id.clone(),
                    actual: room_ctx.room().id().clone(),
                });
            }
            if !room_ctx.room().has_member(&self.owner_principal_id) {
                return Err(MemoryError::OwnerNotRoomMember {
                    owner: self.owner_principal_id.clone(),
                    room_id: target_room_id.clone(),
                });
            }
        }

        let target_visibility = request
            .target_visibility
            .unwrap_or_else(|| request.target_scope.default_visibility());
        validate_visibility(request.target_scope, target_visibility, self.status)?;

        let mut next = self.clone();
        next.scope = request.target_scope;
        next.room_id = request.target_room_id;
        next.bot_id = request.target_bot_id;
        next.visibility = target_visibility;
        next.policy_version = request.policy_version;
        next.revision = self
            .revision
            .checked_next()
            .map_err(|_| MemoryError::InvalidRevision)?;
        next.updated_at = request.updated_at;
        Ok(next)
    }

    /// Creates a non-destructive superseding version (`version + 1`) owned by
    /// the human owner, returning `(superseded_current, new_active_version)`.
    pub fn correct(
        &self,
        caller: &CallerIdentity,
        request: MemoryCorrectionRequest,
    ) -> Result<(Self, Self), MemoryError> {
        match caller {
            CallerIdentity::Bot(_) => return Err(MemoryError::BotCannotCorrectMemory),
            CallerIdentity::Human { principal, .. } => {
                if principal.id() != &self.owner_principal_id {
                    return Err(MemoryError::OwnerAuthorizationRequired);
                }
            }
        }
        if self.status != MemoryLifecycleStatus::Active {
            return Err(MemoryError::MemoryNotActive {
                status: self.status,
            });
        }
        if self.revision != request.expected_revision {
            return Err(MemoryError::StaleRevision {
                expected: request.expected_revision,
                actual: self.revision,
            });
        }
        if !validate_sqlite_timestamp(request.corrected_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "corrected_at",
                value: request.corrected_at,
            });
        }
        if request.corrected_at < self.updated_at {
            return Err(MemoryError::UpdatedBeforeCreated {
                created_at: self.updated_at,
                updated_at: request.corrected_at,
            });
        }

        let next_version = self
            .version
            .checked_next()
            .map_err(|_| MemoryError::VersionOverflow)?;

        let subject = request
            .corrected_subject
            .unwrap_or_else(|| self.subject.clone());

        let new_item = Self::from_spec(MemoryItemSpec {
            memory_id: request.new_memory_id.clone(),
            owner_principal_id: self.owner_principal_id.clone(),
            subject,
            content: request.corrected_content,
            scope: self.scope,
            room_id: self.room_id.clone(),
            bot_id: self.bot_id.clone(),
            visibility: self.visibility,
            author_principal_id: self.owner_principal_id.clone(),
            origin_evidence_ref: request
                .origin_evidence_ref
                .or_else(|| self.origin_evidence_ref.clone()),
            capture_method: MemoryCaptureMethod::UserCorrection,
            created_at: request.corrected_at,
            updated_at: request.corrected_at,
            expires_at: request.expires_at,
            confidence: MemoryConfidence::certain(),
            confirmation_status: MemoryConfirmationStatus::Confirmed,
            status: MemoryLifecycleStatus::Active,
            excluded_from_recall: false,
            version: next_version,
            revision: Revision::new(1).expect("1 fits Revision"),
            policy_version: request.policy_version,
            supersedes_memory_id: Some(self.memory_id.clone()),
            superseded_by_memory_id: None,
        })?;

        let mut superseded = self.clone();
        superseded.status = MemoryLifecycleStatus::Superseded;
        superseded.superseded_by_memory_id = Some(request.new_memory_id);
        superseded.revision = self
            .revision
            .checked_next()
            .map_err(|_| MemoryError::InvalidRevision)?;
        superseded.updated_at = request.corrected_at;

        Ok((superseded, new_item))
    }

    /// Marks the memory as excluded from recall (owner-only).
    pub fn set_excluded_from_recall(
        &self,
        caller: &CallerIdentity,
        excluded: bool,
        expected_revision: Revision,
        updated_at: u64,
    ) -> Result<Self, MemoryError> {
        match caller {
            CallerIdentity::Bot(_) => return Err(MemoryError::BotCannotMutateMemoryLifecycle),
            CallerIdentity::Human { principal, .. } => {
                if principal.id() != &self.owner_principal_id {
                    return Err(MemoryError::OwnerAuthorizationRequired);
                }
            }
        }
        if !matches!(
            self.status,
            MemoryLifecycleStatus::Active | MemoryLifecycleStatus::Excluded
        ) {
            return Err(MemoryError::MemoryNotActive {
                status: self.status,
            });
        }
        if self.revision != expected_revision {
            return Err(MemoryError::StaleRevision {
                expected: expected_revision,
                actual: self.revision,
            });
        }
        if !validate_sqlite_timestamp(updated_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "updated_at",
                value: updated_at,
            });
        }
        if updated_at < self.updated_at {
            return Err(MemoryError::UpdatedBeforeCreated {
                created_at: self.updated_at,
                updated_at,
            });
        }

        let mut next = self.clone();
        next.excluded_from_recall = excluded;
        next.status = if excluded {
            MemoryLifecycleStatus::Excluded
        } else {
            MemoryLifecycleStatus::Active
        };
        next.revision = self
            .revision
            .checked_next()
            .map_err(|_| MemoryError::InvalidRevision)?;
        next.updated_at = updated_at;
        Ok(next)
    }

    /// Marks the memory as forgotten, immediately removing it from retrieval
    /// and setting visibility to [`MemoryVisibility::Deleted`].
    pub fn mark_forgotten(
        &self,
        caller: &CallerIdentity,
        expected_revision: Revision,
        updated_at: u64,
    ) -> Result<Self, MemoryError> {
        match caller {
            CallerIdentity::Bot(_) => return Err(MemoryError::BotCannotMutateMemoryLifecycle),
            CallerIdentity::Human { principal, .. } => {
                if principal.id() != &self.owner_principal_id {
                    return Err(MemoryError::OwnerAuthorizationRequired);
                }
            }
        }
        if self.revision != expected_revision {
            return Err(MemoryError::StaleRevision {
                expected: expected_revision,
                actual: self.revision,
            });
        }
        if !validate_sqlite_timestamp(updated_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "updated_at",
                value: updated_at,
            });
        }
        if updated_at < self.updated_at {
            return Err(MemoryError::UpdatedBeforeCreated {
                created_at: self.updated_at,
                updated_at,
            });
        }

        let mut next = self.clone();
        next.status = MemoryLifecycleStatus::Forgotten;
        next.visibility = MemoryVisibility::Deleted;
        next.excluded_from_recall = true;
        next.revision = self
            .revision
            .checked_next()
            .map_err(|_| MemoryError::InvalidRevision)?;
        next.updated_at = updated_at;
        Ok(next)
    }

    /// Projects this memory item into a [`ProtectedObject`] for centralized
    /// [`PolicyService`] object-visibility enforcement (R012).
    pub fn to_protected_object(&self) -> ProtectedObject {
        let object_id = self.memory_id.to_resource_id();
        if matches!(
            self.status,
            MemoryLifecycleStatus::Forgetting | MemoryLifecycleStatus::Forgotten
        ) || self.visibility == MemoryVisibility::Deleted
        {
            return ProtectedObject {
                object_id,
                surface: ProtectedSurface::Memory,
                visibility: crate::policy::ObjectVisibility::DeletedOrRevoked,
                required_read_role: crate::policy::PrincipalRole::Reader,
                required_write_role: crate::policy::PrincipalRole::Owner,
            };
        }

        // Explicitly restricted memories fail closed for all peers and bots;
        // only the owning human principal retains read access to manage them.
        if self.visibility == MemoryVisibility::Restricted {
            return ProtectedObject::private(
                object_id,
                ProtectedSurface::Memory,
                self.owner_principal_id.clone(),
            );
        }

        match self.scope {
            MemoryScope::UserPrivate => ProtectedObject::private(
                object_id,
                ProtectedSurface::Memory,
                self.owner_principal_id.clone(),
            ),
            MemoryScope::UserBot => {
                let obj = ProtectedObject::private(
                    object_id,
                    ProtectedSurface::Memory,
                    self.owner_principal_id.clone(),
                );
                match &self.bot_id {
                    Some(bot_id) => obj.with_allowed_bot(bot_id.clone()),
                    None => obj,
                }
            }
            MemoryScope::RoomShared | MemoryScope::RoomBot => match &self.room_id {
                Some(room_id) => ProtectedObject::room_scoped(
                    object_id,
                    ProtectedSurface::Memory,
                    room_id.clone(),
                    self.owner_principal_id.clone(),
                ),
                None => ProtectedObject {
                    object_id,
                    surface: ProtectedSurface::Memory,
                    visibility: crate::policy::ObjectVisibility::DeletedOrRevoked,
                    required_read_role: crate::policy::PrincipalRole::Reader,
                    required_write_role: crate::policy::PrincipalRole::Owner,
                },
            },
        }
    }

    /// True if this item is expired at `now_epoch_ms`.
    pub const fn is_expired_at(&self, now_epoch_ms: u64) -> bool {
        match self.expires_at {
            Some(exp) => now_epoch_ms >= exp,
            None => false,
        }
    }

    /// True if this item is active, not excluded, and not expired at `now_epoch_ms`.
    pub const fn is_recallable_at(&self, now_epoch_ms: u64) -> bool {
        self.status.is_recallable()
            && !self.excluded_from_recall
            && !self.is_expired_at(now_epoch_ms)
    }

    pub const fn resource_kind(&self) -> MemoryResourceKind {
        MemoryResourceKind::PersistentMemory
    }

    pub fn memory_id(&self) -> &MemoryId {
        &self.memory_id
    }

    pub fn owner_principal_id(&self) -> &PrincipalId {
        &self.owner_principal_id
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub const fn scope(&self) -> MemoryScope {
        self.scope
    }

    pub fn room_id(&self) -> Option<&RoomId> {
        self.room_id.as_ref()
    }

    pub fn bot_id(&self) -> Option<&BotId> {
        self.bot_id.as_ref()
    }

    pub const fn visibility(&self) -> MemoryVisibility {
        self.visibility
    }

    pub fn author_principal_id(&self) -> &PrincipalId {
        &self.author_principal_id
    }

    pub fn origin_evidence_ref(&self) -> Option<&ResourceId> {
        self.origin_evidence_ref.as_ref()
    }

    pub const fn capture_method(&self) -> MemoryCaptureMethod {
        self.capture_method
    }

    pub const fn created_at(&self) -> u64 {
        self.created_at
    }

    pub const fn updated_at(&self) -> u64 {
        self.updated_at
    }

    pub const fn expires_at(&self) -> Option<u64> {
        self.expires_at
    }

    pub const fn confidence(&self) -> MemoryConfidence {
        self.confidence
    }

    pub const fn confirmation_status(&self) -> MemoryConfirmationStatus {
        self.confirmation_status
    }

    pub const fn status(&self) -> MemoryLifecycleStatus {
        self.status
    }

    pub const fn excluded_from_recall(&self) -> bool {
        self.excluded_from_recall
    }

    pub const fn version(&self) -> MemoryVersion {
        self.version
    }

    pub const fn revision(&self) -> Revision {
        self.revision
    }

    pub const fn policy_version(&self) -> Revision {
        self.policy_version
    }

    pub fn supersedes_memory_id(&self) -> Option<&MemoryId> {
        self.supersedes_memory_id.as_ref()
    }

    pub fn superseded_by_memory_id(&self) -> Option<&MemoryId> {
        self.superseded_by_memory_id.as_ref()
    }
}

/// Request for a bot to propose a pending "Remember this?" [`MemorySuggestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemorySuggestionProposal {
    pub suggestion_id: MemorySuggestionId,
    pub owner_principal_id: PrincipalId,
    pub proposing_bot_display_name: String,
    pub origin_evidence_ref: ResourceId,
    pub proposed_subject: String,
    pub proposed_content: String,
    pub proposed_scope: MemoryScope,
    pub proposed_room_id: Option<RoomId>,
    pub proposed_bot_id: Option<BotId>,
    pub confidence: MemoryConfidence,
    pub created_at: u64,
    pub expires_at: Option<u64>,
}

/// Owner acceptance parameters (with optional scope/subject/content overrides)
/// converting a pending [`MemorySuggestion`] into a confirmed [`MemoryItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestionAcceptanceRequest {
    pub memory_id: MemoryId,
    pub expected_revision: Revision,
    pub override_scope: Option<MemoryScope>,
    pub override_room_id: Option<RoomId>,
    pub override_bot_id: Option<BotId>,
    pub override_subject: Option<String>,
    pub override_content: Option<String>,
    pub expires_at: Option<u64>,
    pub policy_version: Revision,
    pub decided_at: u64,
}

/// Bot-proposed "Remember this?" memory suggestion awaiting explicit owner
/// acceptance or dismissal (R009, R011).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemorySuggestion {
    suggestion_id: MemorySuggestionId,
    owner_principal_id: PrincipalId,
    proposing_bot_id: BotId,
    proposing_bot_principal_id: PrincipalId,
    proposing_bot_display_name: String,
    source_room_id: RoomId,
    room_id: Option<RoomId>,
    source_run_id: BotRunId,
    origin_evidence_ref: ResourceId,
    proposed_subject: String,
    proposed_content: String,
    proposed_scope: MemoryScope,
    proposed_bot_id: Option<BotId>,
    confidence: MemoryConfidence,
    status: MemorySuggestionStatus,
    revision: Revision,
    created_memory_id: Option<MemoryId>,
    expires_at: Option<u64>,
    created_at: u64,
    updated_at: u64,
}

impl MemorySuggestion {
    /// Proposes a pending "Remember this?" suggestion on behalf of an acting bot.
    ///
    /// Requires a [`CallerIdentity::Bot`] whose initiating human user matches
    /// `owner_principal_id`, and a [`RoomMemoryCapturePolicy`] in
    /// [`MemoryCaptureMode::SuggestOnly`].
    pub fn propose(
        caller: &CallerIdentity,
        proposal: MemorySuggestionProposal,
        room_policy: &RoomMemoryCapturePolicy,
    ) -> Result<Self, MemoryError> {
        let attr = match caller {
            CallerIdentity::Bot(attr) => attr,
            CallerIdentity::Human { .. } => return Err(MemoryError::BotCallerRequired),
        };
        if attr.initiating_user().id() != &proposal.owner_principal_id {
            return Err(MemoryError::InitiatingUserOwnerMismatch {
                expected_owner: proposal.owner_principal_id,
                actual_initiating_user: attr.initiating_user().id().clone(),
            });
        }
        if room_policy.room_id() != attr.room_id() {
            return Err(MemoryError::RoomPolicyMismatch {
                expected: attr.room_id().clone(),
                actual: room_policy.room_id().clone(),
            });
        }
        if !room_policy.allows_bot_suggestions() {
            return Err(MemoryError::BotSuggestionsDisabled {
                room_id: room_policy.room_id().clone(),
                mode: room_policy.capture_mode(),
            });
        }

        validate_text_field(
            "proposing_bot_display_name",
            &proposal.proposing_bot_display_name,
            MAX_PROPOSING_BOT_DISPLAY_NAME_LEN,
        )?;
        validate_text_field(
            "proposed_subject",
            &proposal.proposed_subject,
            MAX_MEMORY_SUBJECT_LEN,
        )?;
        validate_text_field(
            "proposed_content",
            &proposal.proposed_content,
            MAX_MEMORY_CONTENT_LEN,
        )?;
        validate_scope_binding(
            proposal.proposed_scope,
            proposal.proposed_room_id.as_ref(),
            proposal.proposed_bot_id.as_ref(),
        )?;
        if let Some(ref target_room) = proposal.proposed_room_id {
            if target_room != room_policy.room_id() {
                return Err(MemoryError::RoomPolicyMismatch {
                    expected: target_room.clone(),
                    actual: room_policy.room_id().clone(),
                });
            }
        }
        if let Some(ref scoped_bot) = proposal.proposed_bot_id {
            if scoped_bot != attr.acting_bot_id() {
                return Err(MemoryError::ProposingBotMismatch {
                    expected_bot: scoped_bot.clone(),
                    actual_bot: attr.acting_bot_id().clone(),
                });
            }
        }

        if !validate_sqlite_timestamp(proposal.created_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "created_at",
                value: proposal.created_at,
            });
        }
        if let Some(expires_at) = proposal.expires_at {
            if !validate_sqlite_timestamp(expires_at) {
                return Err(MemoryError::InvalidTimestamp {
                    field: "expires_at",
                    value: expires_at,
                });
            }
            if expires_at <= proposal.created_at {
                return Err(MemoryError::ExpiresNotAfterCreated {
                    created_at: proposal.created_at,
                    expires_at,
                });
            }
        }

        Ok(Self {
            suggestion_id: proposal.suggestion_id,
            owner_principal_id: proposal.owner_principal_id,
            proposing_bot_id: attr.acting_bot_id().clone(),
            proposing_bot_principal_id: attr.acting_bot_principal().id().clone(),
            proposing_bot_display_name: proposal.proposing_bot_display_name,
            source_room_id: attr.room_id().clone(),
            room_id: proposal.proposed_room_id,
            source_run_id: attr.originating_execution().clone(),
            origin_evidence_ref: proposal.origin_evidence_ref,
            proposed_subject: proposal.proposed_subject,
            proposed_content: proposal.proposed_content,
            proposed_scope: proposal.proposed_scope,
            proposed_bot_id: proposal.proposed_bot_id,
            confidence: proposal.confidence,
            status: MemorySuggestionStatus::Pending,
            revision: Revision::new(1).expect("1 fits Revision"),
            created_memory_id: None,
            expires_at: proposal.expires_at,
            created_at: proposal.created_at,
            updated_at: proposal.created_at,
        })
    }

    /// Explicitly accepts a pending suggestion as the owning human principal,
    /// returning `(accepted_suggestion, confirmed_memory_item)`.
    ///
    /// Bots are unconditionally rejected (`BotCannotDecideSuggestion`).
    pub fn accept(
        &self,
        caller: &CallerIdentity,
        request: SuggestionAcceptanceRequest,
        target_room_policy: Option<&RoomMemoryCapturePolicy>,
    ) -> Result<(Self, MemoryItem), MemoryError> {
        let owner = match caller {
            CallerIdentity::Bot(_) => return Err(MemoryError::BotCannotDecideSuggestion),
            CallerIdentity::Human { principal, .. } => {
                if principal.id() != &self.owner_principal_id {
                    return Err(MemoryError::OwnerAuthorizationRequired);
                }
                principal
            }
        };
        if self.status != MemorySuggestionStatus::Pending {
            return Err(MemoryError::SuggestionNotPending {
                status: self.status,
            });
        }
        if self.revision != request.expected_revision {
            return Err(MemoryError::StaleRevision {
                expected: request.expected_revision,
                actual: self.revision,
            });
        }
        if !validate_sqlite_timestamp(request.decided_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "decided_at",
                value: request.decided_at,
            });
        }
        if request.decided_at < self.created_at {
            return Err(MemoryError::UpdatedBeforeCreated {
                created_at: self.created_at,
                updated_at: request.decided_at,
            });
        }
        if let Some(exp) = self.expires_at {
            if request.decided_at >= exp {
                return Err(MemoryError::SuggestionExpired {
                    expires_at: exp,
                    decided_at: request.decided_at,
                });
            }
        }

        let scope = request.override_scope.unwrap_or(self.proposed_scope);
        let (room_id, bot_id) = match scope {
            MemoryScope::UserPrivate => (request.override_room_id, request.override_bot_id),
            MemoryScope::UserBot => (
                request.override_room_id,
                request
                    .override_bot_id
                    .or_else(|| self.proposed_bot_id.clone())
                    .or_else(|| Some(self.proposing_bot_id.clone())),
            ),
            MemoryScope::RoomShared => (
                request
                    .override_room_id
                    .or_else(|| self.room_id.clone())
                    .or_else(|| Some(self.source_room_id.clone())),
                request.override_bot_id,
            ),
            MemoryScope::RoomBot => (
                request
                    .override_room_id
                    .or_else(|| self.room_id.clone())
                    .or_else(|| Some(self.source_room_id.clone())),
                request
                    .override_bot_id
                    .or_else(|| self.proposed_bot_id.clone())
                    .or_else(|| Some(self.proposing_bot_id.clone())),
            ),
        };
        validate_scope_binding(scope, room_id.as_ref(), bot_id.as_ref())?;

        if let Some(ref target_room) = room_id {
            let policy = target_room_policy.ok_or(MemoryError::RoomPolicyRequiredForRoomScope)?;
            if policy.room_id() != target_room {
                return Err(MemoryError::RoomPolicyMismatch {
                    expected: target_room.clone(),
                    actual: policy.room_id().clone(),
                });
            }
            if !policy.allows_explicit_room_save() {
                return Err(MemoryError::RoomCaptureDisabled {
                    room_id: target_room.clone(),
                });
            }
        }

        let subject = request
            .override_subject
            .unwrap_or_else(|| self.proposed_subject.clone());
        let content = request
            .override_content
            .unwrap_or_else(|| self.proposed_content.clone());

        let created_memory = MemoryItem::from_spec(MemoryItemSpec {
            memory_id: request.memory_id.clone(),
            owner_principal_id: owner.id().clone(),
            subject,
            content,
            scope,
            room_id,
            bot_id,
            visibility: scope.default_visibility(),
            author_principal_id: owner.id().clone(),
            origin_evidence_ref: Some(self.origin_evidence_ref.clone()),
            capture_method: MemoryCaptureMethod::AcceptedBotSuggestion,
            created_at: request.decided_at,
            updated_at: request.decided_at,
            expires_at: request.expires_at,
            confidence: MemoryConfidence::certain(),
            confirmation_status: MemoryConfirmationStatus::Confirmed,
            status: MemoryLifecycleStatus::Active,
            excluded_from_recall: false,
            version: MemoryVersion::initial(),
            revision: Revision::new(1).expect("1 fits Revision"),
            policy_version: request.policy_version,
            supersedes_memory_id: None,
            superseded_by_memory_id: None,
        })?;

        let mut accepted = self.clone();
        accepted.status = MemorySuggestionStatus::Accepted;
        accepted.created_memory_id = Some(request.memory_id);
        accepted.revision = self
            .revision
            .checked_next()
            .map_err(|_| MemoryError::InvalidRevision)?;
        accepted.updated_at = request.decided_at;

        Ok((accepted, created_memory))
    }

    /// Explicitly dismisses a pending suggestion as the owning human principal.
    pub fn dismiss(
        &self,
        caller: &CallerIdentity,
        expected_revision: Revision,
        decided_at: u64,
    ) -> Result<Self, MemoryError> {
        match caller {
            CallerIdentity::Bot(_) => return Err(MemoryError::BotCannotDecideSuggestion),
            CallerIdentity::Human { principal, .. } => {
                if principal.id() != &self.owner_principal_id {
                    return Err(MemoryError::OwnerAuthorizationRequired);
                }
            }
        }
        if self.status != MemorySuggestionStatus::Pending {
            return Err(MemoryError::SuggestionNotPending {
                status: self.status,
            });
        }
        if self.revision != expected_revision {
            return Err(MemoryError::StaleRevision {
                expected: expected_revision,
                actual: self.revision,
            });
        }
        if !validate_sqlite_timestamp(decided_at) {
            return Err(MemoryError::InvalidTimestamp {
                field: "decided_at",
                value: decided_at,
            });
        }
        if decided_at < self.created_at {
            return Err(MemoryError::UpdatedBeforeCreated {
                created_at: self.created_at,
                updated_at: decided_at,
            });
        }

        let mut dismissed = self.clone();
        dismissed.status = MemorySuggestionStatus::Dismissed;
        dismissed.revision = self
            .revision
            .checked_next()
            .map_err(|_| MemoryError::InvalidRevision)?;
        dismissed.updated_at = decided_at;
        Ok(dismissed)
    }

    pub fn suggestion_id(&self) -> &MemorySuggestionId {
        &self.suggestion_id
    }

    pub fn owner_principal_id(&self) -> &PrincipalId {
        &self.owner_principal_id
    }

    pub fn proposing_bot_id(&self) -> &BotId {
        &self.proposing_bot_id
    }

    pub fn proposing_bot_principal_id(&self) -> &PrincipalId {
        &self.proposing_bot_principal_id
    }

    pub fn proposing_bot_display_name(&self) -> &str {
        &self.proposing_bot_display_name
    }

    pub fn room_id(&self) -> Option<&RoomId> {
        self.room_id.as_ref()
    }

    pub fn source_run_id(&self) -> &BotRunId {
        &self.source_run_id
    }

    pub fn origin_evidence_ref(&self) -> &ResourceId {
        &self.origin_evidence_ref
    }

    pub fn proposed_subject(&self) -> &str {
        &self.proposed_subject
    }

    pub fn proposed_content(&self) -> &str {
        &self.proposed_content
    }

    pub const fn proposed_scope(&self) -> MemoryScope {
        self.proposed_scope
    }

    pub fn proposed_bot_id(&self) -> Option<&BotId> {
        self.proposed_bot_id.as_ref()
    }

    pub const fn confidence(&self) -> MemoryConfidence {
        self.confidence
    }

    pub const fn status(&self) -> MemorySuggestionStatus {
        self.status
    }

    pub const fn revision(&self) -> Revision {
        self.revision
    }

    pub fn created_memory_id(&self) -> Option<&MemoryId> {
        self.created_memory_id.as_ref()
    }

    pub const fn expires_at(&self) -> Option<u64> {
        self.expires_at
    }

    pub const fn created_at(&self) -> u64 {
        self.created_at
    }

    pub const fn updated_at(&self) -> u64 {
        self.updated_at
    }
}

/// Audit record emitted for every pre-ranking memory recall authorization check (R012).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRecallRecord {
    pub memory_id: MemoryId,
    pub memory_version: MemoryVersion,
    pub consuming_bot_id: Option<BotId>,
    pub originating_execution: Option<BotRunId>,
    pub outcome: PolicyOutcome,
    pub denial_reason: Option<PolicyDenialReason>,
    pub policy_version: Revision,
    pub recalled_at: u64,
}

/// Visibility-safe citation projection for a recalled memory (R012).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryCitationProjection {
    /// Full expandable citation for an authorized reader.
    Authorized {
        citation_id: MemoryCitationId,
        memory_id: MemoryId,
        visibility: MemoryVisibility,
        version: MemoryVersion,
        scope: MemoryScope,
        owner_principal_id: PrincipalId,
        subject: String,
        excerpt: String,
        origin_evidence_ref: Option<ResourceId>,
        confirmation_status: MemoryConfirmationStatus,
        display_label: String,
        recorded_at: u64,
        recalled_at: u64,
    },
    /// Redacted placeholder for a restricted reader; never exposes private
    /// labels, subjects, owners or excerpts.
    Restricted {
        citation_id: MemoryCitationId,
        memory_id: MemoryId,
        visibility: MemoryVisibility,
        version: MemoryVersion,
        display_label: &'static str,
        redacted_reason: &'static str,
        recalled_at: u64,
    },
}

impl MemoryCitationProjection {
    pub const fn is_authorized(&self) -> bool {
        matches!(self, Self::Authorized { .. })
    }

    pub fn display_label(&self) -> &str {
        match self {
            Self::Authorized { display_label, .. } => display_label,
            Self::Restricted { display_label, .. } => display_label,
        }
    }
}

/// Shared context for pre-ranking memory recall authorization and citation
/// projection (R012).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRecallContext<'a> {
    pub room_context: Option<&'a RoomPolicyContext>,
    pub room_capture_policy: Option<&'a RoomMemoryCapturePolicy>,
    pub policy_version: Revision,
    pub now_epoch_ms: u64,
}

/// Authorizes a candidate [`MemoryItem`] before ranking and context assembly (R012).
///
/// Combines centralized [`PolicyService`] visibility enforcement with
/// memory-specific lifecycle, expiry, bot-scope and room-recall checks, returning
/// a [`MemoryRecallRecord`] recording the memory identifier, version, consuming
/// bot, execution, authorization outcome and policy version.
pub fn authorize_memory_recall(
    policy_service: &PolicyService,
    caller: &ResolvedCaller,
    item: &MemoryItem,
    ctx: MemoryRecallContext<'_>,
) -> MemoryRecallRecord {
    let consuming_bot_id = caller
        .bot_attribution()
        .map(|attr| attr.acting_bot_id().clone());
    let originating_execution = caller
        .bot_attribution()
        .map(|attr| attr.originating_execution().clone());

    let deny = |reason: PolicyDenialReason| MemoryRecallRecord {
        memory_id: item.memory_id.clone(),
        memory_version: item.version,
        consuming_bot_id: consuming_bot_id.clone(),
        originating_execution: originating_execution.clone(),
        outcome: PolicyOutcome::Deny,
        denial_reason: Some(reason),
        policy_version: ctx.policy_version,
        recalled_at: ctx.now_epoch_ms,
    };

    if !item.is_recallable_at(ctx.now_epoch_ms) {
        return deny(PolicyDenialReason::ResourceRevokedOrDeleted);
    }

    // Room-scoped memories fail closed unless a matching room capture policy
    // is supplied and explicitly enables recall (R009, R012).
    if let Some(ref item_room) = item.room_id {
        match ctx.room_capture_policy {
            Some(capture_policy) => {
                if capture_policy.room_id() != item_room {
                    return deny(PolicyDenialReason::RoomMembershipDenied);
                }
                if !capture_policy.memory_recall_enabled() {
                    return deny(PolicyDenialReason::ResourceRevokedOrDeleted);
                }
            }
            None => return deny(PolicyDenialReason::RoomMembershipDenied),
        }
    }

    // Bot-scoped memories (`user_bot`, `room_bot`) restrict bot recall to the exact bound bot.
    if let (Some(bound_bot), Some(acting_bot)) = (&item.bot_id, &consuming_bot_id) {
        if bound_bot != acting_bot {
            return deny(PolicyDenialReason::BotGrantRequired);
        }
    }

    let protected = item.to_protected_object();

    match policy_service.authorize_object_access(
        caller,
        &protected,
        ctx.room_context,
        OperationKind::Read,
        ctx.policy_version,
        ctx.now_epoch_ms,
    ) {
        Ok(_) => MemoryRecallRecord {
            memory_id: item.memory_id.clone(),
            memory_version: item.version,
            consuming_bot_id,
            originating_execution,
            outcome: PolicyOutcome::Allow,
            denial_reason: None,
            policy_version: ctx.policy_version,
            recalled_at: ctx.now_epoch_ms,
        },
        Err(denial) => deny(denial.reason),
    }
}

/// Projects a [`MemoryItem`] into an authorized expandable citation or a
/// neutral restricted placeholder for `reader` (R012).
pub fn project_memory_citation(
    policy_service: &PolicyService,
    reader: &ResolvedCaller,
    item: &MemoryItem,
    citation_id: MemoryCitationId,
    ctx: MemoryRecallContext<'_>,
) -> MemoryCitationProjection {
    let recall = authorize_memory_recall(policy_service, reader, item, ctx);
    if recall.outcome == PolicyOutcome::Allow {
        let display_label: String = item.subject.chars().take(MAX_CITATION_LABEL_LEN).collect();
        let excerpt: String = item
            .content
            .chars()
            .take(MAX_CITATION_EXCERPT_LEN)
            .collect();
        MemoryCitationProjection::Authorized {
            citation_id,
            memory_id: item.memory_id.clone(),
            visibility: item.visibility,
            version: item.version,
            scope: item.scope,
            owner_principal_id: item.owner_principal_id.clone(),
            subject: item.subject.clone(),
            excerpt,
            origin_evidence_ref: item.origin_evidence_ref.clone(),
            confirmation_status: item.confirmation_status,
            display_label,
            recorded_at: item.created_at,
            recalled_at: ctx.now_epoch_ms,
        }
    } else {
        MemoryCitationProjection::Restricted {
            citation_id,
            memory_id: item.memory_id.clone(),
            visibility: MemoryVisibility::Restricted,
            version: item.version,
            display_label: RESTRICTED_CITATION_LABEL,
            redacted_reason: RESTRICTED_CITATION_REASON,
            recalled_at: ctx.now_epoch_ms,
        }
    }
}
