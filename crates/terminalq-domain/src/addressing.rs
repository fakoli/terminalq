//! Addressing preview, separate audience/responder resolution, display-filter
//! invariance and one-level threading rules (D002, D008, R005).

use crate::identity::{PrincipalId, PrincipalKind};
use crate::ids::Revision;
use crate::membership::{
    HistoryBoundary, MembershipError, RoomAction, RoomMember, RoomMembershipRole,
};
use crate::room::RoomId;
use crate::room_policy::{RoomPolicy, RoomReplyPolicyMode, RoomStatus};
use crate::validate_lowercase_identifier;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Stable identifier of a room contribution/message.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContributionId(String);

impl ContributionId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, AddressingError> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(AddressingError::InvalidContributionId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ContributionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Addressing mode selected by a human composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AddressingMode {
    #[default]
    DefaultPolicy,
    ExplicitSelection,
    Broadcast,
}

impl AddressingMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DefaultPolicy => "default_policy",
            Self::ExplicitSelection => "explicit_selection",
            Self::Broadcast => "broadcast",
        }
    }
}

impl fmt::Display for AddressingMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a participant appears in the resolved audience or responder list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecipientReason {
    Selected,
    Mention,
    CoordinatorPolicy,
    Broadcast,
    RoomMember,
}

impl RecipientReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Mention => "mention",
            Self::CoordinatorPolicy => "coordinator_policy",
            Self::Broadcast => "broadcast",
            Self::RoomMember => "room_member",
        }
    }
}

impl fmt::Display for RecipientReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Composer addressing input.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AddressingSelection {
    pub mode: AddressingMode,
    pub selected_principal_ids: Vec<PrincipalId>,
    pub mention_handles: Vec<String>,
    pub broadcast_confirmed: bool,
    pub desk_convened: bool,
    pub humans_only: bool,
}

/// A single resolved participant in either `audience` or `responders`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRecipient {
    pub principal_id: PrincipalId,
    pub kind: PrincipalKind,
    pub display_name: String,
    pub handle: String,
    pub role: RoomMembershipRole,
    pub reason: RecipientReason,
    pub eligible_to_respond: bool,
    pub excluded_reason: Option<String>,
}

/// Request to resolve addressing preview or validate send-time addressing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressingPreviewRequest {
    pub room_id: RoomId,
    pub sender_principal_id: PrincipalId,
    pub body: String,
    pub addressing: AddressingSelection,
    pub expected_roster_revision: Option<Revision>,
    pub expected_policy_revision: Option<Revision>,
    /// Client presentation filter echoed for audit; NEVER alters audience or responders.
    pub active_display_filter_principal_ids: Vec<PrincipalId>,
}

/// Authoritative server-side addressing resolution separating audience and responders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressingPreview {
    pub room_id: RoomId,
    pub roster_revision: Revision,
    pub policy_revision: Revision,
    pub addressing_mode: AddressingMode,
    pub audience: Vec<ResolvedRecipient>,
    pub responders: Vec<ResolvedRecipient>,
    pub unknown_mentions: Vec<String>,
    pub convened_via_desk: bool,
    pub humans_only: bool,
    pub display_filter_ignored: bool,
    pub estimated_bot_runs: u32,
}

/// Reference to an existing parent contribution for one-level threading (D008).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentContributionRef {
    pub contribution_id: ContributionId,
    pub root_contribution_id: ContributionId,
    pub parent_contribution_id: Option<ContributionId>,
    pub room_id: RoomId,
    pub room_seq: u64,
}

/// Resolved one-level thread linkage (D008).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadLink {
    pub root_contribution_id: ContributionId,
    pub parent_contribution_id: Option<ContributionId>,
}

/// History-bounded parent message summary (R005).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentSummaryView {
    pub contribution_id: ContributionId,
    pub root_contribution_id: ContributionId,
    pub restricted_by_history_boundary: bool,
    pub excerpt: Option<String>,
}

/// Fail-closed errors returned during addressing or threading resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressingError {
    InvalidContributionId,
    BlankMessageBody,
    StaleRosterRevision {
        expected: Revision,
        actual: Revision,
    },
    StalePolicyRevision {
        expected: Revision,
        actual: Revision,
    },
    RoomNotActive {
        status: RoomStatus,
    },
    SenderNotInRoster {
        principal_id: PrincipalId,
    },
    DuplicateRosterPrincipal {
        principal_id: PrincipalId,
    },
    SenderUnauthorized(MembershipError),
    UnknownOrInactiveRecipient {
        principal_id: PrincipalId,
    },
    UnresolvedMention {
        mention: String,
    },
    AmbiguousMention {
        mention: String,
        matching_principal_ids: Vec<PrincipalId>,
    },
    EmptyExplicitSelection,
    BroadcastNotAllowed,
    BroadcastConfirmationRequired,
    BroadcastBoundExceeded {
        eligible_responders: u32,
        max_bot_replies: u32,
    },
    ResponderLimitExceeded {
        requested_responders: u32,
        max_bot_replies: u32,
    },
    CoordinatorUnavailable {
        coordinator_principal_id: PrincipalId,
    },
    CrossRoomParent {
        expected_room: RoomId,
        parent_room: RoomId,
    },
    SelfParent {
        contribution_id: ContributionId,
    },
}

impl fmt::Display for AddressingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidContributionId => {
                f.write_str("contribution id must be 1-128 lowercase identifier chars")
            }
            Self::BlankMessageBody => f.write_str("message body must not be blank"),
            Self::StaleRosterRevision { expected, actual } => {
                write!(
                    f,
                    "stale roster revision: expected {expected}, actual {actual}"
                )
            }
            Self::StalePolicyRevision { expected, actual } => {
                write!(
                    f,
                    "stale policy revision: expected {expected}, actual {actual}"
                )
            }
            Self::RoomNotActive { status } => {
                write!(f, "room is not active for addressing (status: {status})")
            }
            Self::SenderNotInRoster { principal_id } => {
                write!(f, "sender {principal_id} is not in the room roster")
            }
            Self::DuplicateRosterPrincipal { principal_id } => {
                write!(
                    f,
                    "duplicate principal {principal_id} in room roster fails closed"
                )
            }
            Self::SenderUnauthorized(err) => write!(f, "sender unauthorized: {err}"),
            Self::UnknownOrInactiveRecipient { principal_id } => {
                write!(
                    f,
                    "selected recipient {principal_id} is not an active room member"
                )
            }
            Self::UnresolvedMention { mention } => {
                write!(f, "mention @{mention} did not match any active room member")
            }
            Self::AmbiguousMention {
                mention,
                matching_principal_ids,
            } => {
                write!(
                    f,
                    "mention @{mention} is ambiguous across {} active room members",
                    matching_principal_ids.len()
                )
            }
            Self::EmptyExplicitSelection => f.write_str(
                "explicit selection mode requires at least one selected recipient or @mention",
            ),
            Self::BroadcastNotAllowed => {
                f.write_str("broadcast addressing is disabled by room policy")
            }
            Self::BroadcastConfirmationRequired => {
                f.write_str("broadcast addressing requires explicit confirmation")
            }
            Self::BroadcastBoundExceeded {
                eligible_responders,
                max_bot_replies,
            } => {
                write!(
                    f,
                    "broadcast would address {eligible_responders} bots, exceeding room ceiling {max_bot_replies}"
                )
            }
            Self::ResponderLimitExceeded {
                requested_responders,
                max_bot_replies,
            } => {
                write!(
                    f,
                    "resolved {requested_responders} bot responders, exceeding room ceiling {max_bot_replies}"
                )
            }
            Self::CoordinatorUnavailable {
                coordinator_principal_id,
            } => {
                write!(
                    f,
                    "configured coordinator {coordinator_principal_id} is not an active bot member"
                )
            }
            Self::CrossRoomParent {
                expected_room,
                parent_room,
            } => {
                write!(
                    f,
                    "parent contribution belongs to room {parent_room}, expected {expected_room}"
                )
            }
            Self::SelfParent { contribution_id } => {
                write!(f, "contribution {contribution_id} cannot reply to itself")
            }
        }
    }
}

impl std::error::Error for AddressingError {}

/// Reserved room specialist desk mention token (case-insensitive `@desk`).
pub const DESK_MENTION_HANDLE: &str = "desk";

/// Extracts `@handle` tokens from a message body without matching email addresses.
pub fn extract_body_mentions(body: &str) -> Vec<String> {
    let bytes = body.as_bytes();
    let mut mentions = Vec::new();
    let mut seen = BTreeSet::new();
    let mut idx = 0;

    while idx < bytes.len() {
        // Inline code and fenced examples are literal text, never requests to
        // run a bot. Treat an unfinished fence as literal through end of input.
        if bytes[idx] == b'`' || bytes[idx..].starts_with(b"~~~") {
            let start = idx;
            while idx < bytes.len() && bytes[idx] == bytes[start] {
                idx += 1;
            }
            let delimiter = &body[start..idx];
            let Some(end) = body[idx..].find(delimiter) else {
                break;
            };
            idx += end + delimiter.len();
            continue;
        }
        if bytes[idx] == b'@' {
            let preceded_by_word = idx > 0
                && (bytes[idx - 1].is_ascii_alphanumeric()
                    || matches!(bytes[idx - 1], b'_' | b'-' | b'.' | b'+'));
            if !preceded_by_word {
                let start = idx + 1;
                if start < bytes.len() && bytes[start].is_ascii_alphanumeric() {
                    let mut end = start + 1;
                    while end < bytes.len()
                        && (bytes[end].is_ascii_alphanumeric()
                            || matches!(bytes[end], b'_' | b'-' | b'.'))
                    {
                        end += 1;
                    }
                    // Strip trailing sentence punctuation like `.` or `-` if present.
                    while end > start && matches!(bytes[end - 1], b'.' | b'-') {
                        end -= 1;
                    }
                    let token_len = end.saturating_sub(start);
                    if token_len > 0 && token_len <= 63 {
                        let raw = &body[start..end];
                        let normalized = raw.to_ascii_lowercase();
                        if seen.insert(normalized) {
                            mentions.push(raw.to_owned());
                        }
                    }
                    idx = end;
                    continue;
                }
            }
        }
        idx += 1;
    }

    mentions
}

fn normalize_mention_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim().strip_prefix('@').unwrap_or(raw.trim());
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn excluded_reason_for(member: &RoomMember) -> Option<String> {
    if member.kind() == PrincipalKind::Human {
        Some("human principals do not execute bot runs".to_owned())
    } else if member.bot_paused() {
        Some("bot is paused in this room".to_owned())
    } else if member.role() == RoomMembershipRole::Viewer {
        Some("viewer role cannot respond".to_owned())
    } else {
        None
    }
}

/// Resolves audience and responders separately from authoritative room policy and roster.
///
/// Display filters (`active_display_filter_principal_ids`) are strictly ignored.
/// Ambiguous mentions, unresolved mentions, and stale roster/policy revisions
/// fail closed without broadening recipients.
pub fn resolve_addressing_preview(
    policy: &RoomPolicy,
    roster: &[RoomMember],
    now_epoch_secs: u64,
    request: &AddressingPreviewRequest,
) -> Result<AddressingPreview, AddressingError> {
    if request.body.trim().is_empty() {
        return Err(AddressingError::BlankMessageBody);
    }
    let effective_status = policy.effective_status_at(now_epoch_secs);
    if !effective_status.allows_writes() {
        return Err(AddressingError::RoomNotActive {
            status: effective_status,
        });
    }
    if let Some(expected) = request.expected_roster_revision {
        if expected != policy.roster_revision() {
            return Err(AddressingError::StaleRosterRevision {
                expected,
                actual: policy.roster_revision(),
            });
        }
    }
    if let Some(expected) = request.expected_policy_revision {
        if expected != policy.policy_revision() {
            return Err(AddressingError::StalePolicyRevision {
                expected,
                actual: policy.policy_revision(),
            });
        }
    }

    // Build authoritative deduplicated roster map first so sender authorization
    // and recipient resolution always consult the exact same member records.
    let mut roster_by_id: BTreeMap<PrincipalId, &RoomMember> = BTreeMap::new();
    for member in roster {
        if roster_by_id
            .insert(member.principal_id().clone(), member)
            .is_some()
        {
            return Err(AddressingError::DuplicateRosterPrincipal {
                principal_id: member.principal_id().clone(),
            });
        }
    }

    let sender = roster_by_id
        .get(&request.sender_principal_id)
        .copied()
        .ok_or_else(|| AddressingError::SenderNotInRoster {
            principal_id: request.sender_principal_id.clone(),
        })?;
    sender
        .authorize(RoomAction::InitiateTurn, effective_status)
        .map_err(AddressingError::SenderUnauthorized)?;

    // Build deterministic map of active roster members.
    let mut active_by_id: BTreeMap<PrincipalId, &RoomMember> = BTreeMap::new();
    for (id, member) in &roster_by_id {
        if member.is_active() {
            active_by_id.insert(id.clone(), *member);
        }
    }

    // Humans-only mode: visible exclusively to active human room members;
    // zero bots are included in audience or scheduled as responders.
    if request.addressing.humans_only {
        let audience: Vec<ResolvedRecipient> = active_by_id
            .iter()
            .filter(|(_, member)| member.kind() == PrincipalKind::Human)
            .map(|(id, member)| ResolvedRecipient {
                principal_id: id.clone(),
                kind: member.kind(),
                display_name: member.display_name().to_owned(),
                handle: member.handle().to_owned(),
                role: member.role(),
                reason: RecipientReason::RoomMember,
                eligible_to_respond: false,
                excluded_reason: excluded_reason_for(member),
            })
            .collect();

        return Ok(AddressingPreview {
            room_id: request.room_id.clone(),
            roster_revision: policy.roster_revision(),
            policy_revision: policy.policy_revision(),
            addressing_mode: AddressingMode::DefaultPolicy,
            audience,
            responders: Vec::new(),
            unknown_mentions: Vec::new(),
            convened_via_desk: false,
            humans_only: true,
            display_filter_ignored: true,
            estimated_bot_runs: 0,
        });
    }

    // Validate explicit selections against active roster.
    let mut explicit_selected: BTreeSet<PrincipalId> = BTreeSet::new();
    for principal_id in &request.addressing.selected_principal_ids {
        if !active_by_id.contains_key(principal_id) {
            return Err(AddressingError::UnknownOrInactiveRecipient {
                principal_id: principal_id.clone(),
            });
        }
        explicit_selected.insert(principal_id.clone());
    }

    // Collect and resolve all @mentions from explicit handles + message body.
    let mut combined_mentions = Vec::new();
    let mut seen_mentions = BTreeSet::new();
    for handle in &request.addressing.mention_handles {
        if let Some(tok) = normalize_mention_token(handle) {
            if seen_mentions.insert(tok.to_ascii_lowercase()) {
                combined_mentions.push(tok);
            }
        }
    }
    for tok in extract_body_mentions(&request.body) {
        if seen_mentions.insert(tok.to_ascii_lowercase()) {
            combined_mentions.push(tok);
        }
    }

    let mut explicit_desk_requested = request.addressing.desk_convened;
    let mut mentioned_ids: BTreeSet<PrincipalId> = BTreeSet::new();
    let mut unknown_mentions: Vec<String> = Vec::new();
    for mention in &combined_mentions {
        let mention_lower = mention.to_ascii_lowercase();
        if mention_lower == DESK_MENTION_HANDLE {
            explicit_desk_requested = true;
            continue;
        }
        let mut matches: Vec<PrincipalId> = active_by_id
            .values()
            .filter(|m| m.handle().eq_ignore_ascii_case(&mention_lower))
            .map(|m| m.principal_id().clone())
            .collect();
        if matches.is_empty() {
            matches = active_by_id
                .values()
                .filter(|m| m.display_name().eq_ignore_ascii_case(&mention_lower))
                .map(|m| m.principal_id().clone())
                .collect();
        }
        match matches.len() {
            0 => {
                unknown_mentions.push(format!("@{mention}"));
            }
            1 => {
                mentioned_ids.insert(matches[0].clone());
            }
            _ => {
                return Err(AddressingError::AmbiguousMention {
                    mention: mention.clone(),
                    matching_principal_ids: matches,
                });
            }
        }
    }

    let max_bot_replies = policy.execution_limits().max_bot_replies_per_message();
    let mut responder_reasons: BTreeMap<PrincipalId, RecipientReason> = BTreeMap::new();
    let mut convened_via_desk = false;

    match request.addressing.mode {
        AddressingMode::Broadcast => {
            if !policy.reply_policy().allow_broadcast() {
                return Err(AddressingError::BroadcastNotAllowed);
            }
            if !request.addressing.broadcast_confirmed {
                return Err(AddressingError::BroadcastConfirmationRequired);
            }
            for member in active_by_id.values() {
                if member.is_eligible_bot_responder() {
                    responder_reasons
                        .insert(member.principal_id().clone(), RecipientReason::Broadcast);
                }
            }
            let eligible_count = u32::try_from(responder_reasons.len()).unwrap_or(u32::MAX);
            if eligible_count > max_bot_replies {
                return Err(AddressingError::BroadcastBoundExceeded {
                    eligible_responders: eligible_count,
                    max_bot_replies,
                });
            }
        }
        AddressingMode::ExplicitSelection | AddressingMode::DefaultPolicy => {
            if explicit_desk_requested {
                for id in &explicit_selected {
                    if active_by_id[id].is_eligible_bot_responder() {
                        responder_reasons.insert(id.clone(), RecipientReason::Selected);
                    }
                }
                for id in &mentioned_ids {
                    if active_by_id[id].is_eligible_bot_responder() {
                        responder_reasons
                            .entry(id.clone())
                            .or_insert(RecipientReason::Mention);
                    }
                }
                let explicit_count = u32::try_from(responder_reasons.len()).unwrap_or(u32::MAX);
                if explicit_count > max_bot_replies {
                    return Err(AddressingError::ResponderLimitExceeded {
                        requested_responders: explicit_count,
                        max_bot_replies,
                    });
                }
                if let Some(coord_id) = policy.reply_policy().coordinator_principal_id() {
                    if (responder_reasons.len() as u32) < max_bot_replies {
                        if let Some(member) = active_by_id.get(coord_id) {
                            if member.is_eligible_bot_responder() {
                                responder_reasons
                                    .entry(coord_id.clone())
                                    .or_insert(RecipientReason::Mention);
                            }
                        }
                    }
                }
                for (id, member) in &active_by_id {
                    if (responder_reasons.len() as u32) >= max_bot_replies {
                        break;
                    }
                    if member.is_eligible_bot_responder() {
                        responder_reasons
                            .entry(id.clone())
                            .or_insert(RecipientReason::Mention);
                    }
                }
                convened_via_desk = !responder_reasons.is_empty();
            } else {
                let has_explicit = !explicit_selected.is_empty() || !mentioned_ids.is_empty();
                if request.addressing.mode == AddressingMode::ExplicitSelection
                    && !has_explicit
                    && unknown_mentions.is_empty()
                {
                    return Err(AddressingError::EmptyExplicitSelection);
                }
                if has_explicit {
                    // Explicit selections and resolved @mentions override default policy (D002).
                    for id in &explicit_selected {
                        if active_by_id[id].is_eligible_bot_responder() {
                            responder_reasons.insert(id.clone(), RecipientReason::Selected);
                        }
                    }
                    for id in &mentioned_ids {
                        if active_by_id[id].is_eligible_bot_responder() {
                            responder_reasons
                                .entry(id.clone())
                                .or_insert(RecipientReason::Mention);
                        }
                    }
                    let requested = u32::try_from(responder_reasons.len()).unwrap_or(u32::MAX);
                    if requested > max_bot_replies {
                        return Err(AddressingError::ResponderLimitExceeded {
                            requested_responders: requested,
                            max_bot_replies,
                        });
                    }
                } else if unknown_mentions.is_empty()
                    && policy.reply_policy().mode() == RoomReplyPolicyMode::CoordinatorOptIn
                {
                    // Coordinator opt-in applies only when no explicit selections or @mentions exist.
                    let coord_id = policy
                        .reply_policy()
                        .coordinator_principal_id()
                        .expect("validated coordinator_opt_in always has coordinator_principal_id");
                    let Some(coord_member) = active_by_id.get(coord_id) else {
                        return Err(AddressingError::CoordinatorUnavailable {
                            coordinator_principal_id: coord_id.clone(),
                        });
                    };
                    if !coord_member.is_eligible_bot_responder() {
                        return Err(AddressingError::CoordinatorUnavailable {
                            coordinator_principal_id: coord_id.clone(),
                        });
                    }
                    responder_reasons.insert(coord_id.clone(), RecipientReason::CoordinatorPolicy);
                }
            }
        }
    }

    // Build separate audience (all active room members) and responders (scheduled bots).
    let mut audience = Vec::with_capacity(active_by_id.len());
    let mut responders = Vec::with_capacity(responder_reasons.len());

    for (id, member) in &active_by_id {
        let reason = if let Some(&r) = responder_reasons.get(id) {
            r
        } else if explicit_selected.contains(id) {
            RecipientReason::Selected
        } else if mentioned_ids.contains(id) {
            RecipientReason::Mention
        } else {
            RecipientReason::RoomMember
        };
        let eligible = member.is_eligible_bot_responder();
        let recipient = ResolvedRecipient {
            principal_id: id.clone(),
            kind: member.kind(),
            display_name: member.display_name().to_owned(),
            handle: member.handle().to_owned(),
            role: member.role(),
            reason,
            eligible_to_respond: eligible,
            excluded_reason: excluded_reason_for(member),
        };
        if responder_reasons.contains_key(id) {
            responders.push(recipient.clone());
        }
        audience.push(recipient);
    }

    let estimated_bot_runs = u32::try_from(responders.len()).unwrap_or(u32::MAX);

    Ok(AddressingPreview {
        room_id: request.room_id.clone(),
        roster_revision: policy.roster_revision(),
        policy_revision: policy.policy_revision(),
        addressing_mode: request.addressing.mode,
        audience,
        responders,
        unknown_mentions,
        convened_via_desk,
        humans_only: false,
        display_filter_ignored: true,
        estimated_bot_runs,
    })
}

/// Resolves one-level threading links for a new contribution (D008).
///
/// Replying to a reply preserves the original `root_contribution_id` while
/// linking `parent_contribution_id` to the immediate parent.
pub fn resolve_thread_link(
    new_contribution_id: &ContributionId,
    room_id: &RoomId,
    parent: Option<&ParentContributionRef>,
) -> Result<ThreadLink, AddressingError> {
    let Some(parent) = parent else {
        return Ok(ThreadLink {
            root_contribution_id: new_contribution_id.clone(),
            parent_contribution_id: None,
        });
    };
    if &parent.room_id != room_id {
        return Err(AddressingError::CrossRoomParent {
            expected_room: room_id.clone(),
            parent_room: parent.room_id.clone(),
        });
    }
    if &parent.contribution_id == new_contribution_id {
        return Err(AddressingError::SelfParent {
            contribution_id: new_contribution_id.clone(),
        });
    }
    Ok(ThreadLink {
        root_contribution_id: parent.root_contribution_id.clone(),
        parent_contribution_id: Some(parent.contribution_id.clone()),
    })
}

/// Projects a parent message preview through a participant's history boundary (R005).
///
/// Restricted parent messages omit text and citations from previews and context.
pub fn resolve_parent_preview(
    parent: &ParentContributionRef,
    viewer_boundary: &HistoryBoundary,
    excerpt: &str,
) -> ParentSummaryView {
    if viewer_boundary.permits_seq(parent.room_seq) {
        ParentSummaryView {
            contribution_id: parent.contribution_id.clone(),
            root_contribution_id: parent.root_contribution_id.clone(),
            restricted_by_history_boundary: false,
            excerpt: Some(excerpt.to_owned()),
        }
    } else {
        ParentSummaryView {
            contribution_id: parent.contribution_id.clone(),
            root_contribution_id: parent.root_contribution_id.clone(),
            restricted_by_history_boundary: true,
            excerpt: None,
        }
    }
}
