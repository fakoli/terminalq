//! Room membership roles, history boundaries, bot disclosures, invitations and
//! removal/archive effects (R003, R004, R005, R006, D001, D005).

use crate::identity::{Principal, PrincipalId, PrincipalKind};
use crate::room::RoomId;
use crate::room_policy::RoomStatus;
use crate::validate_lowercase_identifier;
use std::fmt;

/// Maximum character length of a history boundary summary.
pub const MAX_HISTORY_SUMMARY_LEN: usize = 240;

/// Maximum character length of an invitation context summary.
pub const MAX_CONTEXT_SUMMARY_LEN: usize = 400;

/// Maximum character length of a bot operator name.
pub const MAX_OPERATOR_NAME_LEN: usize = 120;

/// Maximum character length of a bot processing destination.
pub const MAX_PROCESSING_DESTINATION_LEN: usize = 160;

/// Maximum character length of a declared capability or effective permission entry.
pub const MAX_PERMISSION_ENTRY_LEN: usize = 80;

/// Maximum character length of a mention handle (excluding leading `@`).
pub const MAX_HANDLE_LEN: usize = 63;

/// Granular room membership role (R003).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RoomMembershipRole {
    Owner,
    Member,
    Viewer,
}

impl RoomMembershipRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }
}

impl fmt::Display for RoomMembershipRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle status of a room membership record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomMemberStatus {
    Active,
    Invited,
    Removed,
}

impl RoomMemberStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Invited => "invited",
            Self::Removed => "removed",
        }
    }
}

impl fmt::Display for RoomMemberStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Room-scoped actions governed by membership roles and principal kinds (R003).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomAction {
    ManageMembership,
    ManagePolicy,
    ManageRetention,
    CurateRoomPins,
    InitiateTurn,
    PostMessage,
    ReadPermittedContent,
    ManagePersonalPins,
}

/// History visibility mode for a room participant (D005).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryBoundaryMode {
    FutureOnly,
    ExplicitRange,
}

impl HistoryBoundaryMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FutureOnly => "future_only",
            Self::ExplicitRange => "explicit_range",
        }
    }
}

impl fmt::Display for HistoryBoundaryMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stable identifier of a room invitation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InvitationId(String);

impl InvitationId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, MembershipError> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(MembershipError::InvalidInvitationId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for InvitationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lifecycle status of a room invitation (R004).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomInvitationStatus {
    Pending,
    Accepted,
    Revoked,
    Expired,
}

impl RoomInvitationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Revoked => "revoked",
            Self::Expired => "expired",
        }
    }
}

impl fmt::Display for RoomInvitationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Errors returned by room membership, history boundary and invitation checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MembershipError {
    InvalidInvitationId,
    InvalidHandle,
    BotCannotBeOwner {
        principal_id: PrincipalId,
    },
    BotDisclosureRequired {
        principal_id: PrincipalId,
    },
    HumanCannotCarryBotDisclosure {
        principal_id: PrincipalId,
    },
    BlankOperatorName,
    OperatorNameTooLong {
        len: usize,
        max: usize,
    },
    BlankProcessingDestination,
    ProcessingDestinationTooLong {
        len: usize,
        max: usize,
    },
    InvalidPermissionEntry,
    JoiningCannotGrantPersonalResourceAccess,
    JoiningCannotGrantPrivatePublishPermission,
    SequenceOutOfRange {
        seq: u64,
    },
    InvalidHistoryRange {
        visible_from_seq: u64,
        visible_through_seq: u64,
    },
    BlankHistorySummary,
    HistorySummaryTooLong {
        len: usize,
        max: usize,
    },
    BlankContextSummary,
    ContextSummaryTooLong {
        len: usize,
        max: usize,
    },
    MemberNotActive {
        principal_id: PrincipalId,
        status: RoomMemberStatus,
    },
    RoomReadOnly,
    RoomExpired,
    HumanOwnerRequired {
        principal_id: PrincipalId,
        action: RoomAction,
    },
    HumanInitiatorRequired {
        principal_id: PrincipalId,
    },
    RoleDenied {
        principal_id: PrincipalId,
        role: RoomMembershipRole,
        action: RoomAction,
    },
    OwnerRoleCannotBeInvited,
    SharedHumanRoomsDisabled,
    OwnerConfirmationRequiredForBotDisclosure,
    InvalidInvitationExpiry {
        created_at_epoch_secs: u64,
        expires_at_epoch_secs: u64,
    },
    InvitationNotPending {
        status: RoomInvitationStatus,
    },
    InvitationExpired {
        expires_at_epoch_secs: u64,
        now_epoch_secs: u64,
    },
    InvitationIdentityMismatch {
        expected: PrincipalId,
        actual: PrincipalId,
    },
    InvitationKindMismatch {
        expected: PrincipalKind,
        actual: PrincipalKind,
    },
    InvitationConfirmationMismatch,
}

impl fmt::Display for MembershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInvitationId => {
                f.write_str("invitation id must be 1-128 lowercase identifier chars")
            }
            Self::InvalidHandle => {
                f.write_str("mention handle must be 1-63 ASCII alphanumeric or . _ - characters")
            }
            Self::BotCannotBeOwner { principal_id } => {
                write!(
                    f,
                    "bot principal {principal_id} may only be member or viewer, never owner"
                )
            }
            Self::BotDisclosureRequired { principal_id } => {
                write!(
                    f,
                    "bot principal {principal_id} requires operator, destination and permission disclosure"
                )
            }
            Self::HumanCannotCarryBotDisclosure { principal_id } => {
                write!(
                    f,
                    "human principal {principal_id} must not carry bot capability disclosure"
                )
            }
            Self::BlankOperatorName => f.write_str("bot operator name must not be blank"),
            Self::OperatorNameTooLong { len, max } => {
                write!(f, "bot operator name length {len} exceeds maximum {max}")
            }
            Self::BlankProcessingDestination => {
                f.write_str("bot processing destination must not be blank")
            }
            Self::ProcessingDestinationTooLong { len, max } => {
                write!(
                    f,
                    "bot processing destination length {len} exceeds maximum {max}"
                )
            }
            Self::InvalidPermissionEntry => {
                f.write_str("capability and permission entries must be non-blank and <= 80 chars")
            }
            Self::JoiningCannotGrantPersonalResourceAccess => {
                f.write_str("joining a room never grants personal resource access")
            }
            Self::JoiningCannotGrantPrivatePublishPermission => {
                f.write_str("joining a room never grants permission to publish private results")
            }
            Self::SequenceOutOfRange { seq } => {
                write!(
                    f,
                    "sequence number {seq} exceeds SQLite-compatible non-negative integer range"
                )
            }
            Self::InvalidHistoryRange {
                visible_from_seq,
                visible_through_seq,
            } => {
                write!(
                    f,
                    "visible_through_seq ({visible_through_seq}) must be >= visible_from_seq ({visible_from_seq})"
                )
            }
            Self::BlankHistorySummary => f.write_str("history boundary summary must not be blank"),
            Self::HistorySummaryTooLong { len, max } => {
                write!(
                    f,
                    "history boundary summary length {len} exceeds maximum {max}"
                )
            }
            Self::BlankContextSummary => f.write_str("included context summary must not be blank"),
            Self::ContextSummaryTooLong { len, max } => {
                write!(
                    f,
                    "included context summary length {len} exceeds maximum {max}"
                )
            }
            Self::MemberNotActive {
                principal_id,
                status,
            } => {
                write!(f, "member {principal_id} is not active (status: {status})")
            }
            Self::RoomReadOnly => {
                f.write_str("room is archived and allows authorized read-only access only")
            }
            Self::RoomExpired => f.write_str("room is expired and denies all reads and writes"),
            Self::HumanOwnerRequired {
                principal_id,
                action,
            } => {
                write!(
                    f,
                    "action {action:?} requires an active human owner (actor: {principal_id})"
                )
            }
            Self::HumanInitiatorRequired { principal_id } => {
                write!(
                    f,
                    "only human owners and members may initiate turns (actor: {principal_id})"
                )
            }
            Self::RoleDenied {
                principal_id,
                role,
                action,
            } => {
                write!(
                    f,
                    "principal {principal_id} with role {role} is not permitted to perform {action:?}"
                )
            }
            Self::OwnerRoleCannotBeInvited => {
                f.write_str("invitations may only grant member or viewer roles, never owner")
            }
            Self::SharedHumanRoomsDisabled => {
                f.write_str("shared multi-human rooms are disabled by the launch feature flag")
            }
            Self::OwnerConfirmationRequiredForBotDisclosure => {
                f.write_str("owner must confirm bot disclosure before issuing a bot invitation")
            }
            Self::InvalidInvitationExpiry {
                created_at_epoch_secs,
                expires_at_epoch_secs,
            } => {
                write!(
                    f,
                    "invitation expires_at ({expires_at_epoch_secs}) must be after created_at ({created_at_epoch_secs})"
                )
            }
            Self::InvitationNotPending { status } => {
                write!(f, "invitation is not pending (current status: {status})")
            }
            Self::InvitationExpired {
                expires_at_epoch_secs,
                now_epoch_secs,
            } => {
                write!(
                    f,
                    "invitation expired at {expires_at_epoch_secs} (now: {now_epoch_secs})"
                )
            }
            Self::InvitationIdentityMismatch { expected, actual } => {
                write!(
                    f,
                    "invitation is bound to {expected} and cannot be accepted by {actual}"
                )
            }
            Self::InvitationKindMismatch { expected, actual } => {
                write!(
                    f,
                    "invitation principal kind mismatch: expected {expected:?}, got {actual:?}"
                )
            }
            Self::InvitationConfirmationMismatch => f.write_str(
                "joining requires confirming the exact invitation role and history boundary",
            ),
        }
    }
}

impl std::error::Error for MembershipError {}

/// Validates a mention handle without leading `@`, matching
/// `^[A-Za-z0-9](?:[A-Za-z0-9_.-]{0,61}[A-Za-z0-9_])?$` so handles never end
/// in sentence punctuation (`.` or `-`) that mention extraction strips.
pub(crate) fn validate_handle(raw: &str) -> Result<String, MembershipError> {
    let trimmed = raw.strip_prefix('@').unwrap_or(raw);
    let bytes = trimmed.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return Err(MembershipError::InvalidHandle);
    };
    if bytes.len() > MAX_HANDLE_LEN || !first.is_ascii_alphanumeric() {
        return Err(MembershipError::InvalidHandle);
    }
    if !rest
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(MembershipError::InvalidHandle);
    }
    if matches!(bytes.last(), Some(b'.' | b'-')) {
        return Err(MembershipError::InvalidHandle);
    }
    Ok(trimmed.to_owned())
}

/// Participant history visibility boundary (R005, D005).
///
/// Joining defaults to future sequence numbers only (`current_room_seq + 1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryBoundary {
    mode: HistoryBoundaryMode,
    visible_from_seq: u64,
    visible_through_seq: Option<u64>,
    summary: String,
}

impl HistoryBoundary {
    /// Creates the D005 default future-only history boundary starting strictly
    /// after `current_room_seq`.
    pub fn future_only(current_room_seq: u64) -> Result<Self, MembershipError> {
        let next_seq =
            current_room_seq
                .checked_add(1)
                .ok_or(MembershipError::SequenceOutOfRange {
                    seq: current_room_seq,
                })?;
        if next_seq > i64::MAX as u64 {
            return Err(MembershipError::SequenceOutOfRange { seq: next_seq });
        }
        Ok(Self {
            mode: HistoryBoundaryMode::FutureOnly,
            visible_from_seq: next_seq,
            visible_through_seq: None,
            summary: format!("Future messages only (from sequence {next_seq})"),
        })
    }

    /// Creates an explicit history range boundary granted by the owner (D005).
    pub fn explicit_range(
        visible_from_seq: u64,
        visible_through_seq: Option<u64>,
        summary: impl Into<String>,
    ) -> Result<Self, MembershipError> {
        if visible_from_seq > i64::MAX as u64 {
            return Err(MembershipError::SequenceOutOfRange {
                seq: visible_from_seq,
            });
        }
        if let Some(through) = visible_through_seq {
            if through > i64::MAX as u64 {
                return Err(MembershipError::SequenceOutOfRange { seq: through });
            }
            if through < visible_from_seq {
                return Err(MembershipError::InvalidHistoryRange {
                    visible_from_seq,
                    visible_through_seq: through,
                });
            }
        }
        let summary = summary.into();
        let trimmed = summary.trim();
        if trimmed.is_empty() {
            return Err(MembershipError::BlankHistorySummary);
        }
        let len = trimmed.chars().count();
        if len > MAX_HISTORY_SUMMARY_LEN {
            return Err(MembershipError::HistorySummaryTooLong {
                len,
                max: MAX_HISTORY_SUMMARY_LEN,
            });
        }
        Ok(Self {
            mode: HistoryBoundaryMode::ExplicitRange,
            visible_from_seq,
            visible_through_seq,
            summary: trimmed.to_owned(),
        })
    }

    pub const fn mode(&self) -> HistoryBoundaryMode {
        self.mode
    }

    pub const fn visible_from_seq(&self) -> u64 {
        self.visible_from_seq
    }

    pub const fn visible_through_seq(&self) -> Option<u64> {
        self.visible_through_seq
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// Returns true if `room_seq` falls within this participant's permitted history.
    pub const fn permits_seq(&self, room_seq: u64) -> bool {
        if room_seq < self.visible_from_seq {
            return false;
        }
        match self.visible_through_seq {
            Some(through) => room_seq <= through,
            None => true,
        }
    }

    /// Filters a slice of sequence numbers down to those permitted by this boundary.
    pub fn filter_visible_seqs(&self, seqs: &[u64]) -> Vec<u64> {
        seqs.iter()
            .copied()
            .filter(|&seq| self.permits_seq(seq))
            .collect()
    }
}

/// Required bot operator, processing destination and permission disclosure (R004, R005).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotCapabilityDisclosure {
    operator_name: String,
    processing_destination: String,
    requested_capabilities: Vec<String>,
    effective_permissions: Vec<String>,
    personal_resource_access_granted: bool,
    private_publish_permission_granted: bool,
}

impl BotCapabilityDisclosure {
    /// Creates a validated bot disclosure enforcing R004 and R005 invariants.
    ///
    /// Joining a room never grants personal resource access or permission to
    /// publish private results; passing `true` for either fails closed.
    pub fn new(
        operator_name: impl Into<String>,
        processing_destination: impl Into<String>,
        requested_capabilities: Vec<String>,
        effective_permissions: Vec<String>,
        personal_resource_access_granted: bool,
        private_publish_permission_granted: bool,
    ) -> Result<Self, MembershipError> {
        if personal_resource_access_granted {
            return Err(MembershipError::JoiningCannotGrantPersonalResourceAccess);
        }
        if private_publish_permission_granted {
            return Err(MembershipError::JoiningCannotGrantPrivatePublishPermission);
        }
        let operator = operator_name.into();
        let operator_trimmed = operator.trim();
        if operator_trimmed.is_empty() {
            return Err(MembershipError::BlankOperatorName);
        }
        let op_len = operator_trimmed.chars().count();
        if op_len > MAX_OPERATOR_NAME_LEN {
            return Err(MembershipError::OperatorNameTooLong {
                len: op_len,
                max: MAX_OPERATOR_NAME_LEN,
            });
        }
        let dest = processing_destination.into();
        let dest_trimmed = dest.trim();
        if dest_trimmed.is_empty() {
            return Err(MembershipError::BlankProcessingDestination);
        }
        let dest_len = dest_trimmed.chars().count();
        if dest_len > MAX_PROCESSING_DESTINATION_LEN {
            return Err(MembershipError::ProcessingDestinationTooLong {
                len: dest_len,
                max: MAX_PROCESSING_DESTINATION_LEN,
            });
        }

        let clean_caps = validate_permission_list(requested_capabilities)?;
        let clean_perms = validate_permission_list(effective_permissions)?;

        Ok(Self {
            operator_name: operator_trimmed.to_owned(),
            processing_destination: dest_trimmed.to_owned(),
            requested_capabilities: clean_caps,
            effective_permissions: clean_perms,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
        })
    }

    pub fn operator_name(&self) -> &str {
        &self.operator_name
    }

    pub fn processing_destination(&self) -> &str {
        &self.processing_destination
    }

    pub fn requested_capabilities(&self) -> &[String] {
        &self.requested_capabilities
    }

    pub fn effective_permissions(&self) -> &[String] {
        &self.effective_permissions
    }

    pub const fn personal_resource_access_granted(&self) -> bool {
        self.personal_resource_access_granted
    }

    pub const fn private_publish_permission_granted(&self) -> bool {
        self.private_publish_permission_granted
    }
}

fn validate_permission_list(items: Vec<String>) -> Result<Vec<String>, MembershipError> {
    let mut cleaned = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        let len = trimmed.chars().count();
        if trimmed.is_empty() || len > MAX_PERMISSION_ENTRY_LEN {
            return Err(MembershipError::InvalidPermissionEntry);
        }
        cleaned.push(trimmed.to_owned());
    }
    Ok(cleaned)
}

/// Immutable authorship metadata retained after a participant departs or a room archives (R006).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorshipRecord {
    principal_id: PrincipalId,
    kind: PrincipalKind,
    display_name: String,
}

impl AuthorshipRecord {
    pub fn principal_id(&self) -> &PrincipalId {
        &self.principal_id
    }

    pub const fn kind(&self) -> PrincipalKind {
        self.kind
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }
}

/// Mandatory server-side effects triggered when removing a participant (R006).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalEffects {
    pub principal_id: PrincipalId,
    pub close_streams: bool,
    pub block_subsequent_reads: bool,
    pub cancel_work_by_participant: bool,
    pub cancel_work_for_participant: bool,
    pub authorship_retained: bool,
}

/// A room participant with role, status, history boundary and optional bot disclosure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomMember {
    bot_paused: bool,
    principal_id: PrincipalId,
    kind: PrincipalKind,
    display_name: String,
    handle: String,
    role: RoomMembershipRole,
    status: RoomMemberStatus,
    history_boundary: HistoryBoundary,
    bot_disclosure: Option<BotCapabilityDisclosure>,
}

impl RoomMember {
    /// Creates a validated room member enforcing R003 and R004 role/disclosure invariants.
    pub fn new(
        principal: &Principal,
        handle: impl AsRef<str>,
        role: RoomMembershipRole,
        status: RoomMemberStatus,
        history_boundary: HistoryBoundary,
        bot_disclosure: Option<BotCapabilityDisclosure>,
    ) -> Result<Self, MembershipError> {
        let handle = validate_handle(handle.as_ref())?;
        match principal.kind() {
            PrincipalKind::Bot => {
                if role == RoomMembershipRole::Owner {
                    return Err(MembershipError::BotCannotBeOwner {
                        principal_id: principal.id().clone(),
                    });
                }
                if bot_disclosure.is_none() {
                    return Err(MembershipError::BotDisclosureRequired {
                        principal_id: principal.id().clone(),
                    });
                }
            }
            PrincipalKind::Human => {
                if bot_disclosure.is_some() {
                    return Err(MembershipError::HumanCannotCarryBotDisclosure {
                        principal_id: principal.id().clone(),
                    });
                }
            }
        }
        Ok(Self {
            bot_paused: false,
            principal_id: principal.id().clone(),
            kind: principal.kind(),
            display_name: principal.display_name().to_owned(),
            handle,
            role,
            status,
            history_boundary,
            bot_disclosure,
        })
    }

    pub fn principal_id(&self) -> &PrincipalId {
        &self.principal_id
    }

    pub const fn kind(&self) -> PrincipalKind {
        self.kind
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn handle(&self) -> &str {
        &self.handle
    }

    pub const fn role(&self) -> RoomMembershipRole {
        self.role
    }

    pub const fn status(&self) -> RoomMemberStatus {
        self.status
    }

    pub fn history_boundary(&self) -> &HistoryBoundary {
        &self.history_boundary
    }

    pub fn bot_disclosure(&self) -> Option<&BotCapabilityDisclosure> {
        self.bot_disclosure.as_ref()
    }

    pub const fn is_active(&self) -> bool {
        matches!(self.status, RoomMemberStatus::Active)
    }

    #[must_use]
    pub fn with_bot_paused(mut self, paused: bool) -> Self {
        self.bot_paused = self.kind == PrincipalKind::Bot && paused;
        self
    }

    pub const fn bot_paused(&self) -> bool {
        self.bot_paused
    }

    /// Pausing suppresses replies without revoking membership or changing grants.
    pub const fn is_eligible_bot_responder(&self) -> bool {
        !self.bot_paused
            && matches!(
                (self.status, self.kind, self.role),
                (
                    RoomMemberStatus::Active,
                    PrincipalKind::Bot,
                    RoomMembershipRole::Member
                )
            )
    }

    /// Evaluates whether this member may perform `action` given `room_status` (R003, R006).
    pub fn authorize(
        &self,
        action: RoomAction,
        room_status: RoomStatus,
    ) -> Result<(), MembershipError> {
        if self.status != RoomMemberStatus::Active {
            return Err(MembershipError::MemberNotActive {
                principal_id: self.principal_id.clone(),
                status: self.status,
            });
        }
        match room_status {
            RoomStatus::Expired => return Err(MembershipError::RoomExpired),
            RoomStatus::Archived if action != RoomAction::ReadPermittedContent => {
                return Err(MembershipError::RoomReadOnly);
            }
            _ => {}
        }

        match action {
            RoomAction::ManageMembership
            | RoomAction::ManagePolicy
            | RoomAction::ManageRetention
            | RoomAction::CurateRoomPins => {
                if self.kind == PrincipalKind::Human && self.role == RoomMembershipRole::Owner {
                    Ok(())
                } else {
                    Err(MembershipError::HumanOwnerRequired {
                        principal_id: self.principal_id.clone(),
                        action,
                    })
                }
            }
            RoomAction::InitiateTurn => {
                if self.kind != PrincipalKind::Human {
                    return Err(MembershipError::HumanInitiatorRequired {
                        principal_id: self.principal_id.clone(),
                    });
                }
                match self.role {
                    RoomMembershipRole::Owner | RoomMembershipRole::Member => Ok(()),
                    RoomMembershipRole::Viewer => Err(MembershipError::RoleDenied {
                        principal_id: self.principal_id.clone(),
                        role: self.role,
                        action,
                    }),
                }
            }
            RoomAction::PostMessage if self.bot_paused => Err(MembershipError::RoleDenied {
                principal_id: self.principal_id.clone(),
                role: self.role,
                action,
            }),
            RoomAction::PostMessage => match self.role {
                RoomMembershipRole::Owner | RoomMembershipRole::Member => Ok(()),
                RoomMembershipRole::Viewer => Err(MembershipError::RoleDenied {
                    principal_id: self.principal_id.clone(),
                    role: self.role,
                    action,
                }),
            },
            RoomAction::ReadPermittedContent => Ok(()),
            RoomAction::ManagePersonalPins => {
                if self.kind == PrincipalKind::Human {
                    Ok(())
                } else {
                    Err(MembershipError::RoleDenied {
                        principal_id: self.principal_id.clone(),
                        role: self.role,
                        action,
                    })
                }
            }
        }
    }

    /// Evaluates whether this member can read a room sequence number (R005, R006).
    pub fn can_view_seq(
        &self,
        room_seq: u64,
        room_status: RoomStatus,
    ) -> Result<bool, MembershipError> {
        self.authorize(RoomAction::ReadPermittedContent, room_status)?;
        Ok(self.history_boundary.permits_seq(room_seq))
    }

    /// Produces an immutable authorship record retained after departure (R006).
    pub fn authorship(&self) -> AuthorshipRecord {
        AuthorshipRecord {
            principal_id: self.principal_id.clone(),
            kind: self.kind,
            display_name: self.display_name.clone(),
        }
    }

    /// Removes this member and returns both the updated removed record and the
    /// mandatory R006 stream/read/work cancellation effects.
    pub fn remove(&self) -> (Self, RemovalEffects) {
        let mut removed = self.clone();
        removed.status = RoomMemberStatus::Removed;
        let effects = RemovalEffects {
            principal_id: self.principal_id.clone(),
            close_streams: true,
            block_subsequent_reads: true,
            cancel_work_by_participant: true,
            cancel_work_for_participant: true,
            authorship_retained: true,
        };
        (removed, effects)
    }
}

/// Identity-bound, expiring, revocable room invitation (R004, D001, D005).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomInvitation {
    invitation_id: InvitationId,
    room_id: RoomId,
    invitee_principal_id: PrincipalId,
    invitee_kind: PrincipalKind,
    invitee_handle: String,
    invited_by_principal_id: PrincipalId,
    role: RoomMembershipRole,
    status: RoomInvitationStatus,
    history_boundary: HistoryBoundary,
    included_context_summary: String,
    bot_disclosure: Option<BotCapabilityDisclosure>,
    owner_confirmed_disclosure: bool,
    created_at_epoch_secs: u64,
    expires_at_epoch_secs: u64,
}

impl RoomInvitation {
    /// Issues a validated invitation from an active human owner.
    #[allow(clippy::too_many_arguments)]
    pub fn issue(
        invitation_id: InvitationId,
        room_id: RoomId,
        inviter: &RoomMember,
        room_status: RoomStatus,
        shared_human_rooms_enabled: bool,
        invitee_principal_id: PrincipalId,
        invitee_kind: PrincipalKind,
        invitee_handle: impl AsRef<str>,
        role: RoomMembershipRole,
        history_boundary: HistoryBoundary,
        included_context_summary: impl Into<String>,
        bot_disclosure: Option<BotCapabilityDisclosure>,
        owner_confirmed_disclosure: bool,
        created_at_epoch_secs: u64,
        expires_at_epoch_secs: u64,
    ) -> Result<Self, MembershipError> {
        inviter.authorize(RoomAction::ManageMembership, room_status)?;
        if role == RoomMembershipRole::Owner {
            return Err(MembershipError::OwnerRoleCannotBeInvited);
        }
        if invitee_kind == PrincipalKind::Human && !shared_human_rooms_enabled {
            return Err(MembershipError::SharedHumanRoomsDisabled);
        }
        if created_at_epoch_secs > i64::MAX as u64
            || expires_at_epoch_secs > i64::MAX as u64
            || expires_at_epoch_secs <= created_at_epoch_secs
        {
            return Err(MembershipError::InvalidInvitationExpiry {
                created_at_epoch_secs,
                expires_at_epoch_secs,
            });
        }
        let invitee_handle = validate_handle(invitee_handle.as_ref())?;
        let summary = included_context_summary.into();
        let trimmed_summary = summary.trim();
        if trimmed_summary.is_empty() {
            return Err(MembershipError::BlankContextSummary);
        }
        let summary_len = trimmed_summary.chars().count();
        if summary_len > MAX_CONTEXT_SUMMARY_LEN {
            return Err(MembershipError::ContextSummaryTooLong {
                len: summary_len,
                max: MAX_CONTEXT_SUMMARY_LEN,
            });
        }

        match invitee_kind {
            PrincipalKind::Bot => {
                if bot_disclosure.is_none() {
                    return Err(MembershipError::BotDisclosureRequired {
                        principal_id: invitee_principal_id,
                    });
                }
                if !owner_confirmed_disclosure {
                    return Err(MembershipError::OwnerConfirmationRequiredForBotDisclosure);
                }
            }
            PrincipalKind::Human => {
                if bot_disclosure.is_some() {
                    return Err(MembershipError::HumanCannotCarryBotDisclosure {
                        principal_id: invitee_principal_id,
                    });
                }
            }
        }

        Ok(Self {
            invitation_id,
            room_id,
            invitee_principal_id,
            invitee_kind,
            invitee_handle,
            invited_by_principal_id: inviter.principal_id().clone(),
            role,
            status: RoomInvitationStatus::Pending,
            history_boundary,
            included_context_summary: trimmed_summary.to_owned(),
            bot_disclosure,
            owner_confirmed_disclosure,
            created_at_epoch_secs,
            expires_at_epoch_secs,
        })
    }

    pub fn invitation_id(&self) -> &InvitationId {
        &self.invitation_id
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub fn invitee_principal_id(&self) -> &PrincipalId {
        &self.invitee_principal_id
    }

    pub const fn invitee_kind(&self) -> PrincipalKind {
        self.invitee_kind
    }

    pub fn invited_by_principal_id(&self) -> &PrincipalId {
        &self.invited_by_principal_id
    }

    pub const fn role(&self) -> RoomMembershipRole {
        self.role
    }

    pub const fn status(&self) -> RoomInvitationStatus {
        self.status
    }

    pub fn history_boundary(&self) -> &HistoryBoundary {
        &self.history_boundary
    }

    pub fn included_context_summary(&self) -> &str {
        &self.included_context_summary
    }

    pub fn bot_disclosure(&self) -> Option<&BotCapabilityDisclosure> {
        self.bot_disclosure.as_ref()
    }

    pub const fn owner_confirmed_disclosure(&self) -> bool {
        self.owner_confirmed_disclosure
    }

    pub const fn created_at_epoch_secs(&self) -> u64 {
        self.created_at_epoch_secs
    }

    pub const fn expires_at_epoch_secs(&self) -> u64 {
        self.expires_at_epoch_secs
    }

    /// Accepts an invitation after verifying identity binding, expiry, room
    /// status, D001 shared-human-room gate, and explicit confirmation of role
    /// and history boundary (R004, D001).
    pub fn accept(
        &self,
        acceptor: &Principal,
        room_status: RoomStatus,
        shared_human_rooms_enabled: bool,
        confirmed_role: RoomMembershipRole,
        confirmed_history_boundary: &HistoryBoundary,
        now_epoch_secs: u64,
    ) -> Result<(Self, RoomMember), MembershipError> {
        match room_status {
            RoomStatus::Expired => return Err(MembershipError::RoomExpired),
            RoomStatus::Archived => return Err(MembershipError::RoomReadOnly),
            RoomStatus::Active => {}
        }
        if self.invitee_kind == PrincipalKind::Human && !shared_human_rooms_enabled {
            return Err(MembershipError::SharedHumanRoomsDisabled);
        }
        if self.status != RoomInvitationStatus::Pending {
            return Err(MembershipError::InvitationNotPending {
                status: self.status,
            });
        }
        if now_epoch_secs >= self.expires_at_epoch_secs {
            return Err(MembershipError::InvitationExpired {
                expires_at_epoch_secs: self.expires_at_epoch_secs,
                now_epoch_secs,
            });
        }
        if acceptor.id() != &self.invitee_principal_id {
            return Err(MembershipError::InvitationIdentityMismatch {
                expected: self.invitee_principal_id.clone(),
                actual: acceptor.id().clone(),
            });
        }
        if acceptor.kind() != self.invitee_kind {
            return Err(MembershipError::InvitationKindMismatch {
                expected: self.invitee_kind,
                actual: acceptor.kind(),
            });
        }
        if confirmed_role != self.role || confirmed_history_boundary != &self.history_boundary {
            return Err(MembershipError::InvitationConfirmationMismatch);
        }

        let member = RoomMember::new(
            acceptor,
            &self.invitee_handle,
            self.role,
            RoomMemberStatus::Active,
            self.history_boundary.clone(),
            self.bot_disclosure.clone(),
        )?;
        let mut accepted = self.clone();
        accepted.status = RoomInvitationStatus::Accepted;
        Ok((accepted, member))
    }

    /// Revokes a pending invitation on behalf of an active human owner (R004).
    pub fn revoke(
        &self,
        actor: &RoomMember,
        room_status: RoomStatus,
    ) -> Result<Self, MembershipError> {
        actor.authorize(RoomAction::ManageMembership, room_status)?;
        if self.status != RoomInvitationStatus::Pending {
            return Err(MembershipError::InvitationNotPending {
                status: self.status,
            });
        }
        let mut revoked = self.clone();
        revoked.status = RoomInvitationStatus::Revoked;
        Ok(revoked)
    }
}
