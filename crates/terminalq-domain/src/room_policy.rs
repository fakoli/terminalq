//! Room lifetimes, reply policies, execution limits and temporary-room retention.
//!
//! Pure, framework-free domain invariants for `terminalq-02-rooms` (D001, D002,
//! D006, D007). All constructors and transitions fail closed.

use crate::identity::{Principal, PrincipalId};
use crate::ids::Revision;
use crate::room::RoomId;
use std::fmt;

/// Serialized per-bot active turn ceiling per room in v1 (D007).
pub const DEFAULT_MAX_ACTIVE_TURNS_PER_BOT: u32 = 1;

/// Default maximum direct bot replies scheduled per human message (D007).
pub const DEFAULT_MAX_BOT_REPLIES_PER_MESSAGE: u32 = 3;

/// Minimum allowed direct bot replies per human message.
pub const MIN_BOT_REPLIES_PER_MESSAGE: u32 = 1;

/// Default maximum handoff hop depth per turn (D007).
pub const DEFAULT_MAX_HANDOFF_HOPS: u32 = 2;

/// Default maximum total bot runs across direct replies and handoffs in one turn.
pub const DEFAULT_MAX_RUNS_PER_TURN: u32 = 12;

/// Minimum allowed total bot runs per turn.
pub const MIN_RUNS_PER_TURN: u32 = 1;

/// Default maximum shared tool calls across all branches of one turn.
pub const DEFAULT_MAX_TOOL_CALLS_PER_TURN: u32 = 64;

/// Default shared token budget across all runs of one turn.
pub const DEFAULT_TOKEN_BUDGET: u64 = 200_000;

/// Minimum allowed shared token budget per turn.
pub const MIN_TOKEN_BUDGET: u64 = 256;

/// Default per-run execution timeout ceiling in seconds (D007).
pub const DEFAULT_RUN_TIMEOUT_SECONDS: u64 = 60;

/// Minimum allowed per-run execution timeout in seconds.
pub const MIN_RUN_TIMEOUT_SECONDS: u64 = 5;

/// Default temporary room lifetime in hours (D006).
pub const DEFAULT_TEMPORARY_TTL_HOURS: u32 = 24;

/// Minimum allowed temporary room lifetime in hours.
pub const MIN_TEMPORARY_TTL_HOURS: u32 = 1;

/// Maximum allowed temporary room lifetime in hours.
pub const MAX_TEMPORARY_TTL_HOURS: u32 = 168;

/// Maximum content purge SLA window after temporary room expiry in minutes (D006).
pub const MAX_TEMPORARY_PURGE_WITHIN_MINUTES: u32 = 60;

/// Maximum character length of a temporary retention notice.
pub const MAX_RETENTION_NOTICE_LEN: usize = 500;

/// Maximum character length of a tombstone policy reason.
pub const MAX_POLICY_REASON_LEN: usize = 240;

const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_MINUTE: u64 = 60;

/// Default plain-language retention notice shown before temporary room creation (D006).
pub const DEFAULT_TEMPORARY_RETENTION_NOTICE: &str = "Temporary room expires after 24 hours (renewable before expiry), disables durable memory by default, excludes content from backups, purges content within 60 minutes of expiry, and retains only a minimal non-content tombstone.";

/// Room lifetime policy: persistent or expiring temporary room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomKind {
    Persistent,
    Temporary,
}

impl RoomKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Persistent => "persistent",
            Self::Temporary => "temporary",
        }
    }
}

impl fmt::Display for RoomKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Authoritative lifecycle status of a room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomStatus {
    Active,
    Archived,
    Expired,
}

impl RoomStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
            Self::Expired => "expired",
        }
    }

    /// True when authorized participants may read permitted history.
    ///
    /// Active and archived rooms permit authorized reads (R006); expired
    /// temporary rooms immediately deny all reads and writes (D006).
    pub const fn allows_reads(self) -> bool {
        matches!(self, Self::Active | Self::Archived)
    }

    /// True when new messages, turns, invitations or policy mutations are permitted.
    pub const fn allows_writes(self) -> bool {
        matches!(self, Self::Active)
    }

    /// True when no further lifecycle transitions are possible.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Archived | Self::Expired)
    }
}

impl fmt::Display for RoomStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Default reply policy mode (D002).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomReplyPolicyMode {
    /// Only explicit selections and resolved `@mentions` trigger bot replies.
    ExplicitOnly,
    /// Opt-in coordinator bot handles unaddressed human messages.
    CoordinatorOptIn,
}

impl RoomReplyPolicyMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitOnly => "explicit_only",
            Self::CoordinatorOptIn => "coordinator_opt_in",
        }
    }
}

impl fmt::Display for RoomReplyPolicyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Errors returned when constructing or mutating room policy and retention state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomPolicyError {
    CoordinatorRequiredForOptIn,
    CoordinatorForbiddenInExplicitOnly,
    CoordinatorMustBeBot {
        principal_id: PrincipalId,
    },
    ExecutionLimitOutOfBounds {
        field: &'static str,
        value: u64,
        min: u64,
        max: u64,
    },
    ExecutionLimitCannotBeRaised {
        field: &'static str,
        current: u64,
        requested: u64,
    },
    InvalidTemporaryTtlHours {
        requested: u32,
        min: u32,
        max: u32,
    },
    InvalidPurgeWindowMinutes {
        requested: u32,
        min: u32,
        max: u32,
    },
    TombstoneMustBeRetained,
    BlankRetentionNotice,
    RetentionNoticeTooLong {
        len: usize,
        max: usize,
    },
    BlankPolicyReason,
    PolicyReasonTooLong {
        len: usize,
        max: usize,
    },
    PurgedBeforeExpiry {
        expired_at_epoch_secs: u64,
        purged_at_epoch_secs: u64,
    },
    StalePolicyRevision {
        expected: Revision,
        actual: Revision,
    },
    RoomNotActive {
        status: RoomStatus,
    },
    OperationRequiresTemporaryRoom,
    TemporaryRoomAlreadyExpired {
        expires_at_epoch_secs: u64,
        now_epoch_secs: u64,
    },
    TimestampOverflow,
    RevisionOverflow,
}

impl fmt::Display for RoomPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CoordinatorRequiredForOptIn => {
                f.write_str("coordinator_opt_in reply policy requires a coordinator_principal_id")
            }
            Self::CoordinatorForbiddenInExplicitOnly => {
                f.write_str("explicit_only reply policy must not set coordinator_principal_id")
            }
            Self::CoordinatorMustBeBot { principal_id } => {
                write!(f, "coordinator principal {principal_id} must be a bot")
            }
            Self::ExecutionLimitOutOfBounds {
                field,
                value,
                min,
                max,
            } => {
                write!(
                    f,
                    "execution limit {field}={value} is outside allowed bounds [{min}, {max}]"
                )
            }
            Self::ExecutionLimitCannotBeRaised {
                field,
                current,
                requested,
            } => {
                write!(
                    f,
                    "execution limit {field} cannot be raised from {current} to {requested}"
                )
            }
            Self::InvalidTemporaryTtlHours {
                requested,
                min,
                max,
            } => {
                write!(
                    f,
                    "temporary room ttl_hours={requested} is outside allowed bounds [{min}, {max}]"
                )
            }
            Self::InvalidPurgeWindowMinutes {
                requested,
                min,
                max,
            } => {
                write!(
                    f,
                    "temporary room purge_within_minutes={requested} is outside allowed bounds [{min}, {max}]"
                )
            }
            Self::TombstoneMustBeRetained => {
                f.write_str("temporary rooms must retain a minimal non-content tombstone")
            }
            Self::BlankRetentionNotice => f.write_str("retention notice must not be blank"),
            Self::RetentionNoticeTooLong { len, max } => {
                write!(
                    f,
                    "retention notice length {len} exceeds maximum {max} characters"
                )
            }
            Self::BlankPolicyReason => f.write_str("tombstone policy reason must not be blank"),
            Self::PolicyReasonTooLong { len, max } => {
                write!(
                    f,
                    "tombstone policy reason length {len} exceeds maximum {max} characters"
                )
            }
            Self::PurgedBeforeExpiry {
                expired_at_epoch_secs,
                purged_at_epoch_secs,
            } => {
                write!(
                    f,
                    "purged_at ({purged_at_epoch_secs}) cannot precede expired_at ({expired_at_epoch_secs})"
                )
            }
            Self::StalePolicyRevision { expected, actual } => {
                write!(
                    f,
                    "stale policy revision: expected {expected}, actual {actual}"
                )
            }
            Self::RoomNotActive { status } => {
                write!(f, "room is not active (current status: {status})")
            }
            Self::OperationRequiresTemporaryRoom => {
                f.write_str("operation is only valid for temporary rooms")
            }
            Self::TemporaryRoomAlreadyExpired {
                expires_at_epoch_secs,
                now_epoch_secs,
            } => {
                write!(
                    f,
                    "temporary room expired at {expires_at_epoch_secs} (now: {now_epoch_secs})"
                )
            }
            Self::TimestampOverflow => f.write_str("timestamp arithmetic overflowed"),
            Self::RevisionOverflow => f.write_str("revision arithmetic overflowed"),
        }
    }
}

impl std::error::Error for RoomPolicyError {}

/// Server-enforced room reply and addressing policy (D002).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomReplyPolicy {
    mode: RoomReplyPolicyMode,
    coordinator_principal_id: Option<PrincipalId>,
    allow_broadcast: bool,
    allow_handoffs: bool,
}

impl Default for RoomReplyPolicy {
    fn default() -> Self {
        Self::explicit_only(true, true)
    }
}

impl RoomReplyPolicy {
    /// Creates an explicit-only reply policy (D002 default).
    pub const fn explicit_only(allow_broadcast: bool, allow_handoffs: bool) -> Self {
        Self {
            mode: RoomReplyPolicyMode::ExplicitOnly,
            coordinator_principal_id: None,
            allow_broadcast,
            allow_handoffs,
        }
    }

    /// Creates a validated reply policy from explicit fields.
    pub fn new(
        mode: RoomReplyPolicyMode,
        coordinator_principal_id: Option<PrincipalId>,
        allow_broadcast: bool,
        allow_handoffs: bool,
    ) -> Result<Self, RoomPolicyError> {
        match (mode, &coordinator_principal_id) {
            (RoomReplyPolicyMode::CoordinatorOptIn, None) => {
                return Err(RoomPolicyError::CoordinatorRequiredForOptIn);
            }
            (RoomReplyPolicyMode::ExplicitOnly, Some(_)) => {
                return Err(RoomPolicyError::CoordinatorForbiddenInExplicitOnly);
            }
            _ => {}
        }
        Ok(Self {
            mode,
            coordinator_principal_id,
            allow_broadcast,
            allow_handoffs,
        })
    }

    /// Creates an opt-in coordinator reply policy, ensuring the coordinator is a bot.
    pub fn coordinator_opt_in(
        coordinator: &Principal,
        allow_broadcast: bool,
        allow_handoffs: bool,
    ) -> Result<Self, RoomPolicyError> {
        if !coordinator.is_bot() {
            return Err(RoomPolicyError::CoordinatorMustBeBot {
                principal_id: coordinator.id().clone(),
            });
        }
        Ok(Self {
            mode: RoomReplyPolicyMode::CoordinatorOptIn,
            coordinator_principal_id: Some(coordinator.id().clone()),
            allow_broadcast,
            allow_handoffs,
        })
    }

    pub const fn mode(&self) -> RoomReplyPolicyMode {
        self.mode
    }

    pub fn coordinator_principal_id(&self) -> Option<&PrincipalId> {
        self.coordinator_principal_id.as_ref()
    }

    pub const fn allow_broadcast(&self) -> bool {
        self.allow_broadcast
    }

    pub const fn allow_handoffs(&self) -> bool {
        self.allow_handoffs
    }
}

/// Shared per-room turn execution ceilings (D007).
///
/// Owners may lower limits below the D007 defaults, never raise them above
/// defaults or drop them below safe minimums.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoomExecutionLimits {
    max_active_turns_per_bot: u32,
    max_bot_replies_per_message: u32,
    max_handoff_hops: u32,
    max_runs_per_turn: u32,
    max_tool_calls_per_turn: u32,
    token_budget: u64,
    run_timeout_seconds: u64,
}

impl Default for RoomExecutionLimits {
    fn default() -> Self {
        Self {
            max_active_turns_per_bot: DEFAULT_MAX_ACTIVE_TURNS_PER_BOT,
            max_bot_replies_per_message: DEFAULT_MAX_BOT_REPLIES_PER_MESSAGE,
            max_handoff_hops: DEFAULT_MAX_HANDOFF_HOPS,
            max_runs_per_turn: DEFAULT_MAX_RUNS_PER_TURN,
            max_tool_calls_per_turn: DEFAULT_MAX_TOOL_CALLS_PER_TURN,
            token_budget: DEFAULT_TOKEN_BUDGET,
            run_timeout_seconds: DEFAULT_RUN_TIMEOUT_SECONDS,
        }
    }
}

impl RoomExecutionLimits {
    /// Validates and constructs per-room execution limits bounded by D007 ceilings.
    pub fn new(
        max_active_turns_per_bot: u32,
        max_bot_replies_per_message: u32,
        max_handoff_hops: u32,
        max_runs_per_turn: u32,
        max_tool_calls_per_turn: u32,
        token_budget: u64,
        run_timeout_seconds: u64,
    ) -> Result<Self, RoomPolicyError> {
        if max_active_turns_per_bot != DEFAULT_MAX_ACTIVE_TURNS_PER_BOT {
            return Err(RoomPolicyError::ExecutionLimitOutOfBounds {
                field: "max_active_turns_per_bot",
                value: u64::from(max_active_turns_per_bot),
                min: u64::from(DEFAULT_MAX_ACTIVE_TURNS_PER_BOT),
                max: u64::from(DEFAULT_MAX_ACTIVE_TURNS_PER_BOT),
            });
        }
        if !(MIN_BOT_REPLIES_PER_MESSAGE..=DEFAULT_MAX_BOT_REPLIES_PER_MESSAGE)
            .contains(&max_bot_replies_per_message)
        {
            return Err(RoomPolicyError::ExecutionLimitOutOfBounds {
                field: "max_bot_replies_per_message",
                value: u64::from(max_bot_replies_per_message),
                min: u64::from(MIN_BOT_REPLIES_PER_MESSAGE),
                max: u64::from(DEFAULT_MAX_BOT_REPLIES_PER_MESSAGE),
            });
        }
        if max_handoff_hops > DEFAULT_MAX_HANDOFF_HOPS {
            return Err(RoomPolicyError::ExecutionLimitOutOfBounds {
                field: "max_handoff_hops",
                value: u64::from(max_handoff_hops),
                min: 0,
                max: u64::from(DEFAULT_MAX_HANDOFF_HOPS),
            });
        }
        if !(MIN_RUNS_PER_TURN..=DEFAULT_MAX_RUNS_PER_TURN).contains(&max_runs_per_turn) {
            return Err(RoomPolicyError::ExecutionLimitOutOfBounds {
                field: "max_runs_per_turn",
                value: u64::from(max_runs_per_turn),
                min: u64::from(MIN_RUNS_PER_TURN),
                max: u64::from(DEFAULT_MAX_RUNS_PER_TURN),
            });
        }
        if max_tool_calls_per_turn > DEFAULT_MAX_TOOL_CALLS_PER_TURN {
            return Err(RoomPolicyError::ExecutionLimitOutOfBounds {
                field: "max_tool_calls_per_turn",
                value: u64::from(max_tool_calls_per_turn),
                min: 0,
                max: u64::from(DEFAULT_MAX_TOOL_CALLS_PER_TURN),
            });
        }
        if !(MIN_TOKEN_BUDGET..=DEFAULT_TOKEN_BUDGET).contains(&token_budget) {
            return Err(RoomPolicyError::ExecutionLimitOutOfBounds {
                field: "token_budget",
                value: token_budget,
                min: MIN_TOKEN_BUDGET,
                max: DEFAULT_TOKEN_BUDGET,
            });
        }
        if !(MIN_RUN_TIMEOUT_SECONDS..=DEFAULT_RUN_TIMEOUT_SECONDS).contains(&run_timeout_seconds) {
            return Err(RoomPolicyError::ExecutionLimitOutOfBounds {
                field: "run_timeout_seconds",
                value: run_timeout_seconds,
                min: MIN_RUN_TIMEOUT_SECONDS,
                max: DEFAULT_RUN_TIMEOUT_SECONDS,
            });
        }
        Ok(Self {
            max_active_turns_per_bot,
            max_bot_replies_per_message,
            max_handoff_hops,
            max_runs_per_turn,
            max_tool_calls_per_turn,
            token_budget,
            run_timeout_seconds,
        })
    }

    /// Monotonically tightens limits, rejecting any field that attempts to rise
    /// above the current room limit.
    pub fn tighten(self, next: Self) -> Result<Self, RoomPolicyError> {
        if next.max_active_turns_per_bot > self.max_active_turns_per_bot {
            return Err(RoomPolicyError::ExecutionLimitCannotBeRaised {
                field: "max_active_turns_per_bot",
                current: u64::from(self.max_active_turns_per_bot),
                requested: u64::from(next.max_active_turns_per_bot),
            });
        }
        if next.max_bot_replies_per_message > self.max_bot_replies_per_message {
            return Err(RoomPolicyError::ExecutionLimitCannotBeRaised {
                field: "max_bot_replies_per_message",
                current: u64::from(self.max_bot_replies_per_message),
                requested: u64::from(next.max_bot_replies_per_message),
            });
        }
        if next.max_handoff_hops > self.max_handoff_hops {
            return Err(RoomPolicyError::ExecutionLimitCannotBeRaised {
                field: "max_handoff_hops",
                current: u64::from(self.max_handoff_hops),
                requested: u64::from(next.max_handoff_hops),
            });
        }
        if next.max_runs_per_turn > self.max_runs_per_turn {
            return Err(RoomPolicyError::ExecutionLimitCannotBeRaised {
                field: "max_runs_per_turn",
                current: u64::from(self.max_runs_per_turn),
                requested: u64::from(next.max_runs_per_turn),
            });
        }
        if next.max_tool_calls_per_turn > self.max_tool_calls_per_turn {
            return Err(RoomPolicyError::ExecutionLimitCannotBeRaised {
                field: "max_tool_calls_per_turn",
                current: u64::from(self.max_tool_calls_per_turn),
                requested: u64::from(next.max_tool_calls_per_turn),
            });
        }
        if next.token_budget > self.token_budget {
            return Err(RoomPolicyError::ExecutionLimitCannotBeRaised {
                field: "token_budget",
                current: self.token_budget,
                requested: next.token_budget,
            });
        }
        if next.run_timeout_seconds > self.run_timeout_seconds {
            return Err(RoomPolicyError::ExecutionLimitCannotBeRaised {
                field: "run_timeout_seconds",
                current: self.run_timeout_seconds,
                requested: next.run_timeout_seconds,
            });
        }
        Ok(next)
    }

    pub const fn max_active_turns_per_bot(self) -> u32 {
        self.max_active_turns_per_bot
    }

    pub const fn max_bot_replies_per_message(self) -> u32 {
        self.max_bot_replies_per_message
    }

    pub const fn max_handoff_hops(self) -> u32 {
        self.max_handoff_hops
    }

    pub const fn max_runs_per_turn(self) -> u32 {
        self.max_runs_per_turn
    }

    pub const fn max_tool_calls_per_turn(self) -> u32 {
        self.max_tool_calls_per_turn
    }

    pub const fn token_budget(self) -> u64 {
        self.token_budget
    }

    pub const fn run_timeout_seconds(self) -> u64 {
        self.run_timeout_seconds
    }

    pub const fn run_timeout_ms(self) -> u64 {
        self.run_timeout_seconds * 1_000
    }
}

/// Explicit temporary room expiry and retention exception terms (D006).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemporaryRoomRetention {
    ttl_hours: u32,
    purge_within_minutes: u32,
    durable_memory_enabled: bool,
    backup_excluded: bool,
    tombstone_retained: bool,
    retention_notice: String,
}

impl Default for TemporaryRoomRetention {
    fn default() -> Self {
        Self {
            ttl_hours: DEFAULT_TEMPORARY_TTL_HOURS,
            purge_within_minutes: MAX_TEMPORARY_PURGE_WITHIN_MINUTES,
            durable_memory_enabled: false,
            backup_excluded: true,
            tombstone_retained: true,
            retention_notice: DEFAULT_TEMPORARY_RETENTION_NOTICE.to_owned(),
        }
    }
}

impl TemporaryRoomRetention {
    /// Constructs validated temporary room retention rules.
    pub fn new(
        ttl_hours: u32,
        purge_within_minutes: u32,
        durable_memory_enabled: bool,
        backup_excluded: bool,
        tombstone_retained: bool,
        retention_notice: impl Into<String>,
    ) -> Result<Self, RoomPolicyError> {
        if !(MIN_TEMPORARY_TTL_HOURS..=MAX_TEMPORARY_TTL_HOURS).contains(&ttl_hours) {
            return Err(RoomPolicyError::InvalidTemporaryTtlHours {
                requested: ttl_hours,
                min: MIN_TEMPORARY_TTL_HOURS,
                max: MAX_TEMPORARY_TTL_HOURS,
            });
        }
        if !(1..=MAX_TEMPORARY_PURGE_WITHIN_MINUTES).contains(&purge_within_minutes) {
            return Err(RoomPolicyError::InvalidPurgeWindowMinutes {
                requested: purge_within_minutes,
                min: 1,
                max: MAX_TEMPORARY_PURGE_WITHIN_MINUTES,
            });
        }
        if !tombstone_retained {
            return Err(RoomPolicyError::TombstoneMustBeRetained);
        }
        let notice = retention_notice.into();
        let trimmed = notice.trim();
        if trimmed.is_empty() {
            return Err(RoomPolicyError::BlankRetentionNotice);
        }
        let len = trimmed.chars().count();
        if len > MAX_RETENTION_NOTICE_LEN {
            return Err(RoomPolicyError::RetentionNoticeTooLong {
                len,
                max: MAX_RETENTION_NOTICE_LEN,
            });
        }
        Ok(Self {
            ttl_hours,
            purge_within_minutes,
            durable_memory_enabled,
            backup_excluded,
            tombstone_retained: true,
            retention_notice: trimmed.to_owned(),
        })
    }

    pub const fn ttl_hours(&self) -> u32 {
        self.ttl_hours
    }

    pub const fn purge_within_minutes(&self) -> u32 {
        self.purge_within_minutes
    }

    pub const fn durable_memory_enabled(&self) -> bool {
        self.durable_memory_enabled
    }

    pub const fn backup_excluded(&self) -> bool {
        self.backup_excluded
    }

    pub const fn tombstone_retained(&self) -> bool {
        self.tombstone_retained
    }

    pub fn retention_notice(&self) -> &str {
        &self.retention_notice
    }
}

/// Minimal non-content tombstone retained after temporary room expiry/purge (D006).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemporaryRoomTombstone {
    room_id: RoomId,
    expired_at_epoch_secs: u64,
    purged_at_epoch_secs: Option<u64>,
    policy_reason: String,
}

fn validate_epoch_secs(ts: u64) -> Result<u64, RoomPolicyError> {
    if ts > i64::MAX as u64 {
        return Err(RoomPolicyError::TimestampOverflow);
    }
    Ok(ts)
}

impl TemporaryRoomTombstone {
    pub fn new(
        room_id: RoomId,
        expired_at_epoch_secs: u64,
        purged_at_epoch_secs: Option<u64>,
        policy_reason: impl Into<String>,
    ) -> Result<Self, RoomPolicyError> {
        validate_epoch_secs(expired_at_epoch_secs)?;
        if let Some(purged_at) = purged_at_epoch_secs {
            validate_epoch_secs(purged_at)?;
            if purged_at < expired_at_epoch_secs {
                return Err(RoomPolicyError::PurgedBeforeExpiry {
                    expired_at_epoch_secs,
                    purged_at_epoch_secs: purged_at,
                });
            }
        }
        let reason = policy_reason.into();
        let trimmed = reason.trim();
        if trimmed.is_empty() {
            return Err(RoomPolicyError::BlankPolicyReason);
        }
        let len = trimmed.chars().count();
        if len > MAX_POLICY_REASON_LEN {
            return Err(RoomPolicyError::PolicyReasonTooLong {
                len,
                max: MAX_POLICY_REASON_LEN,
            });
        }
        Ok(Self {
            room_id,
            expired_at_epoch_secs,
            purged_at_epoch_secs,
            policy_reason: trimmed.to_owned(),
        })
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub const fn expired_at_epoch_secs(&self) -> u64 {
        self.expired_at_epoch_secs
    }

    pub const fn purged_at_epoch_secs(&self) -> Option<u64> {
        self.purged_at_epoch_secs
    }

    pub fn policy_reason(&self) -> &str {
        &self.policy_reason
    }

    /// True when content purge completed within the ≤1h SLA window (D006).
    pub const fn is_within_purge_sla(&self, purge_within_minutes: u32) -> bool {
        let Some(purged_at) = self.purged_at_epoch_secs else {
            return false;
        };
        let sla_secs = (purge_within_minutes as u64).saturating_mul(SECONDS_PER_MINUTE);
        purged_at.saturating_sub(self.expired_at_epoch_secs) <= sla_secs
    }
}

/// Authoritative room policy, concurrency revisions and retention rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomPolicy {
    room_kind: RoomKind,
    room_status: RoomStatus,
    reply_policy: RoomReplyPolicy,
    execution_limits: RoomExecutionLimits,
    policy_revision: Revision,
    roster_revision: Revision,
    durable_memory_enabled: bool,
    backup_excluded: bool,
    shared_human_rooms_enabled: bool,
    expires_at_epoch_secs: Option<u64>,
    archived_at_epoch_secs: Option<u64>,
    temporary_retention: Option<TemporaryRoomRetention>,
}

impl RoomPolicy {
    /// Creates a persistent room with D001, D002 and D007 defaults.
    pub fn new_persistent() -> Self {
        Self {
            room_kind: RoomKind::Persistent,
            room_status: RoomStatus::Active,
            reply_policy: RoomReplyPolicy::default(),
            execution_limits: RoomExecutionLimits::default(),
            policy_revision: Revision::zero(),
            roster_revision: Revision::zero(),
            durable_memory_enabled: true,
            backup_excluded: false,
            shared_human_rooms_enabled: false,
            expires_at_epoch_secs: None,
            archived_at_epoch_secs: None,
            temporary_retention: None,
        }
    }

    /// Creates a temporary room with 24h renewable TTL and durable-memory-off defaults (D006).
    pub fn new_temporary(
        now_epoch_secs: u64,
        retention: TemporaryRoomRetention,
    ) -> Result<Self, RoomPolicyError> {
        validate_epoch_secs(now_epoch_secs)?;
        let ttl_secs = u64::from(retention.ttl_hours())
            .checked_mul(SECONDS_PER_HOUR)
            .ok_or(RoomPolicyError::TimestampOverflow)?;
        let expires_at_epoch_secs = now_epoch_secs
            .checked_add(ttl_secs)
            .ok_or(RoomPolicyError::TimestampOverflow)?;
        validate_epoch_secs(expires_at_epoch_secs)?;
        Ok(Self {
            room_kind: RoomKind::Temporary,
            room_status: RoomStatus::Active,
            reply_policy: RoomReplyPolicy::default(),
            execution_limits: RoomExecutionLimits::default(),
            policy_revision: Revision::zero(),
            roster_revision: Revision::zero(),
            durable_memory_enabled: retention.durable_memory_enabled(),
            backup_excluded: retention.backup_excluded(),
            shared_human_rooms_enabled: false,
            expires_at_epoch_secs: Some(expires_at_epoch_secs),
            archived_at_epoch_secs: None,
            temporary_retention: Some(retention),
        })
    }

    /// Creates a temporary room using the standard 24h D006 defaults.
    pub fn new_temporary_default(now_epoch_secs: u64) -> Result<Self, RoomPolicyError> {
        Self::new_temporary(now_epoch_secs, TemporaryRoomRetention::default())
    }

    pub const fn room_kind(&self) -> RoomKind {
        self.room_kind
    }

    pub const fn room_status(&self) -> RoomStatus {
        self.room_status
    }

    pub fn reply_policy(&self) -> &RoomReplyPolicy {
        &self.reply_policy
    }

    pub const fn execution_limits(&self) -> RoomExecutionLimits {
        self.execution_limits
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }

    pub const fn roster_revision(&self) -> Revision {
        self.roster_revision
    }

    pub const fn durable_memory_enabled(&self) -> bool {
        self.durable_memory_enabled
    }

    pub const fn backup_excluded(&self) -> bool {
        self.backup_excluded
    }

    pub const fn shared_human_rooms_enabled(&self) -> bool {
        self.shared_human_rooms_enabled
    }

    pub const fn expires_at_epoch_secs(&self) -> Option<u64> {
        self.expires_at_epoch_secs
    }

    pub const fn archived_at_epoch_secs(&self) -> Option<u64> {
        self.archived_at_epoch_secs
    }

    pub fn temporary_retention(&self) -> Option<&TemporaryRoomRetention> {
        self.temporary_retention.as_ref()
    }

    /// Enables or disables the D001 shared multi-human rooms feature flag.
    pub fn with_shared_human_rooms_enabled(mut self, enabled: bool) -> Self {
        self.shared_human_rooms_enabled = enabled;
        self
    }

    /// Returns true if the room is expired at `now_epoch_secs`.
    pub const fn is_expired_at(&self, now_epoch_secs: u64) -> bool {
        if matches!(self.room_status, RoomStatus::Expired) {
            return true;
        }
        match (self.room_kind, self.expires_at_epoch_secs) {
            (RoomKind::Temporary, Some(expires_at)) => now_epoch_secs >= expires_at,
            _ => false,
        }
    }

    /// Computes the effective room status at `now_epoch_secs`, failing closed to
    /// [`RoomStatus::Expired`] as soon as a temporary room passes its deadline.
    pub const fn effective_status_at(&self, now_epoch_secs: u64) -> RoomStatus {
        if self.is_expired_at(now_epoch_secs) {
            RoomStatus::Expired
        } else {
            self.room_status
        }
    }

    fn ensure_active_unexpired(&self, now_epoch_secs: u64) -> Result<(), RoomPolicyError> {
        if self.room_status != RoomStatus::Active {
            return Err(RoomPolicyError::RoomNotActive {
                status: self.room_status,
            });
        }
        if let Some(expires_at) = self.expires_at_epoch_secs {
            if now_epoch_secs >= expires_at {
                return Err(RoomPolicyError::TemporaryRoomAlreadyExpired {
                    expires_at_epoch_secs: expires_at,
                    now_epoch_secs,
                });
            }
        }
        Ok(())
    }

    fn next_policy_revision(&self) -> Result<Revision, RoomPolicyError> {
        self.policy_revision
            .checked_next()
            .map_err(|_| RoomPolicyError::RevisionOverflow)
    }

    /// Updates the reply policy after checking expected policy revision and active status.
    pub fn update_reply_policy(
        &self,
        expected_policy_revision: Revision,
        reply_policy: RoomReplyPolicy,
        now_epoch_secs: u64,
    ) -> Result<Self, RoomPolicyError> {
        self.ensure_active_unexpired(now_epoch_secs)?;
        if expected_policy_revision != self.policy_revision {
            return Err(RoomPolicyError::StalePolicyRevision {
                expected: expected_policy_revision,
                actual: self.policy_revision,
            });
        }
        let mut next = self.clone();
        next.reply_policy = reply_policy;
        next.policy_revision = self.next_policy_revision()?;
        Ok(next)
    }

    /// Lowers or replaces execution limits within D007 ceilings.
    pub fn update_execution_limits(
        &self,
        expected_policy_revision: Revision,
        limits: RoomExecutionLimits,
        now_epoch_secs: u64,
    ) -> Result<Self, RoomPolicyError> {
        self.ensure_active_unexpired(now_epoch_secs)?;
        if expected_policy_revision != self.policy_revision {
            return Err(RoomPolicyError::StalePolicyRevision {
                expected: expected_policy_revision,
                actual: self.policy_revision,
            });
        }
        let mut next = self.clone();
        next.execution_limits = limits;
        next.policy_revision = self.next_policy_revision()?;
        Ok(next)
    }

    /// Extends an active temporary room's expiry deadline before expiry (D006).
    pub fn renew(&self, now_epoch_secs: u64, extend_hours: u32) -> Result<Self, RoomPolicyError> {
        if self.room_kind != RoomKind::Temporary {
            return Err(RoomPolicyError::OperationRequiresTemporaryRoom);
        }
        validate_epoch_secs(now_epoch_secs)?;
        self.ensure_active_unexpired(now_epoch_secs)?;
        if !(MIN_TEMPORARY_TTL_HOURS..=MAX_TEMPORARY_TTL_HOURS).contains(&extend_hours) {
            return Err(RoomPolicyError::InvalidTemporaryTtlHours {
                requested: extend_hours,
                min: MIN_TEMPORARY_TTL_HOURS,
                max: MAX_TEMPORARY_TTL_HOURS,
            });
        }
        let extend_secs = u64::from(extend_hours)
            .checked_mul(SECONDS_PER_HOUR)
            .ok_or(RoomPolicyError::TimestampOverflow)?;
        let current_expires_at = self
            .expires_at_epoch_secs
            .ok_or(RoomPolicyError::OperationRequiresTemporaryRoom)?;
        let new_expires_at = current_expires_at
            .checked_add(extend_secs)
            .ok_or(RoomPolicyError::TimestampOverflow)?;
        validate_epoch_secs(new_expires_at)?;

        let mut next = self.clone();
        next.expires_at_epoch_secs = Some(new_expires_at);
        next.policy_revision = self.next_policy_revision()?;
        Ok(next)
    }

    /// Promotes an active temporary room to a persistent room before expiry (D006).
    pub fn promote_to_persistent(
        &self,
        now_epoch_secs: u64,
        enable_durable_memory: bool,
    ) -> Result<Self, RoomPolicyError> {
        if self.room_kind != RoomKind::Temporary {
            return Err(RoomPolicyError::OperationRequiresTemporaryRoom);
        }
        self.ensure_active_unexpired(now_epoch_secs)?;
        let mut next = self.clone();
        next.room_kind = RoomKind::Persistent;
        next.expires_at_epoch_secs = None;
        next.temporary_retention = None;
        next.backup_excluded = false;
        next.durable_memory_enabled = enable_durable_memory;
        next.policy_revision = self.next_policy_revision()?;
        Ok(next)
    }

    /// Archives an active room into authorized read-only history (R006).
    pub fn archive(&self, now_epoch_secs: u64) -> Result<Self, RoomPolicyError> {
        validate_epoch_secs(now_epoch_secs)?;
        self.ensure_active_unexpired(now_epoch_secs)?;
        let mut next = self.clone();
        next.room_status = RoomStatus::Archived;
        next.archived_at_epoch_secs = Some(now_epoch_secs);
        next.policy_revision = self.next_policy_revision()?;
        Ok(next)
    }

    /// Expires an active temporary room and produces its minimal non-content tombstone (D006).
    pub fn expire(
        &self,
        room_id: RoomId,
        now_epoch_secs: u64,
        policy_reason: impl Into<String>,
    ) -> Result<(Self, TemporaryRoomTombstone), RoomPolicyError> {
        if self.room_kind != RoomKind::Temporary {
            return Err(RoomPolicyError::OperationRequiresTemporaryRoom);
        }
        if self.room_status != RoomStatus::Active {
            return Err(RoomPolicyError::RoomNotActive {
                status: self.room_status,
            });
        }
        let tombstone = TemporaryRoomTombstone::new(room_id, now_epoch_secs, None, policy_reason)?;
        let mut next = self.clone();
        next.room_status = RoomStatus::Expired;
        next.policy_revision = self.next_policy_revision()?;
        Ok((next, tombstone))
    }

    /// Increments the room's roster revision when membership changes on an active room.
    pub fn bump_roster_revision(&self, now_epoch_secs: u64) -> Result<Self, RoomPolicyError> {
        self.ensure_active_unexpired(now_epoch_secs)?;
        let mut next = self.clone();
        next.roster_revision = self
            .roster_revision
            .checked_next()
            .map_err(|_| RoomPolicyError::RevisionOverflow)?;
        Ok(next)
    }
}
