//! Durable room message persistence, one-level root/parent threading, separate
//! audience/responder addressing resolution, broadcast preview bounds, and
//! atomic message + turn + bot-run + idempotency + durable-event commits
//! (`terminalq-02-rooms:T206`).
//!
//! All state mutations execute inside short `BEGIN IMMEDIATE` SQLite transactions
//! so message rows, FTS5 search documents, scheduling intent (`room_turns` and
//! queued `room_bot_runs`), idempotency records and durable events commit
//! atomically. Preview operations are strictly read-only.

#![forbid(unsafe_code)]

use crate::idempotency::{NewIdempotencyRecord, RequestFingerprint, insert_record, load_record};
use crate::membership::{BoundedPrincipalSummary, ParentMessageSummaryRecord};
use crate::room_lifecycle::{RoomConflictCode, RoomValidationError, is_contract_identifier};
use chrono::DateTime;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use terminalq_domain::addressing::{
    AddressingError, AddressingMode, AddressingPreviewRequest, AddressingSelection, ContributionId,
    DESK_MENTION_HANDLE, ParentContributionRef, RecipientReason, extract_body_mentions,
    resolve_addressing_preview, resolve_parent_preview, resolve_thread_link,
};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::membership::{
    BotCapabilityDisclosure, HistoryBoundary, RoomAction, RoomMember, RoomMemberStatus,
    RoomMembershipRole,
};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{
    RoomExecutionLimits, RoomKind, RoomPolicy, RoomReplyPolicy, RoomReplyPolicyMode, RoomStatus,
};

/// Maximum message body length in Unicode scalar values (`contracts/openapi.yaml`).
pub const MAX_MESSAGE_BODY_CHARS: usize = 8_000;

/// Default page size for `GET /api/v1/rooms/{room_id}/messages`.
pub const DEFAULT_MESSAGE_LIST_LIMIT: u32 = 50;

/// Maximum page size for `GET /api/v1/rooms/{room_id}/messages`.
pub const MAX_MESSAGE_LIST_LIMIT: u32 = 200;

/// Maximum character length for `RebriefDeltaRow.field_label` (`contracts/openapi.yaml`).
pub const MAX_REBRIEF_DELTA_LABEL_CHARS: usize = 64;

/// Maximum character length for `RebriefDeltaRow.previous_value` and `current_value`.
pub const MAX_REBRIEF_DELTA_VALUE_CHARS: usize = 400;

/// Maximum character length for `RebriefDeltaRow.delta_badge`.
pub const MAX_REBRIEF_DELTA_BADGE_CHARS: usize = 32;

const REBRIEF_BRIEFING_RESOURCE_KIND: &str = "rebrief_briefing_version";
const REBRIEF_COMPARISON_RESOURCE_KIND: &str = "rebrief_comparison_summary";
const TURN_THREAD_METADATA_RESOURCE_KIND: &str = "turn_thread_metadata";
const MINUS_SIGN: char = '−';

const MAX_PARENT_EXCERPT_CHARS: usize = 240;
const DEFAULT_BOT_OPERATOR_NAME: &str = "TerminalQ Local Runtime";
const DEFAULT_BOT_PROCESSING_DESTINATION: &str = "local-loopback-synthetic";
const DEFAULT_BOT_MEMBER_CAPABILITIES: &[&str] = &["room.read", "room.dispatch"];
const OP_ROOM_MESSAGE_CREATE: &str = "roomMessageCreate";

/// Controlled failures returned by [`MessageStore`].
#[derive(Debug)]
pub enum MessageStoreError {
    Validation(Vec<RoomValidationError>),
    Conflict { code: RoomConflictCode },
    Forbidden,
    RoomNotFound,
    NotFound,
    RoomExpired,
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for MessageStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(f, "message validation failed ({} error(s))", errors.len())
            }
            Self::Conflict { code } => write!(f, "message conflict: {}", code.as_str()),
            Self::Forbidden => {
                f.write_str("principal is not permitted to perform this room message operation")
            }
            Self::RoomNotFound => f.write_str("room does not exist"),
            Self::NotFound => f.write_str("requested message resource does not exist"),
            Self::RoomExpired => f.write_str("temporary room has expired"),
            Self::Storage(error) => write!(f, "message storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt message state: {detail}"),
        }
    }
}

impl std::error::Error for MessageStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for MessageStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

// ============================================================================
// Wire-compatible records matching `contracts/openapi.yaml`
// ============================================================================

/// Wire-compatible principal summary matching `components.schemas.PrincipalSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrincipalSummaryRecord {
    pub principal_id: String,
    pub kind: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

/// Wire-compatible watermark matching `components.schemas.Watermark`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatermarkRecord {
    pub event_seq: u64,
    pub captured_at: String,
}

/// Wire-compatible resolved recipient matching `components.schemas.ResolvedRecipient`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedRecipientRecord {
    pub principal_id: String,
    pub kind: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub room_role: String,
    pub reason: String,
    pub eligible_to_respond: bool,
    pub excluded_reason: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_humans_only_audience(kind: &str, audience: &[PrincipalSummaryRecord]) -> Option<bool> {
    if kind == "message"
        && !audience.is_empty()
        && audience.iter().all(|member| member.kind == "human")
    {
        Some(true)
    } else {
        None
    }
}

/// Wire-compatible preview matching `components.schemas.RoomMessagePreviewResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMessagePreviewRecord {
    pub room_id: String,
    pub roster_revision: u64,
    pub policy_revision: u64,
    pub addressing_mode: String,
    pub audience: Vec<ResolvedRecipientRecord>,
    pub responders: Vec<ResolvedRecipientRecord>,
    pub ambiguous_mentions: Vec<String>,
    #[serde(default)]
    pub unknown_mentions: Vec<String>,
    #[serde(default)]
    pub convened_via_desk: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub humans_only: bool,
    pub broadcast_bound_exceeded: bool,
    pub display_filter_ignored: bool,
    pub estimated_bot_runs: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_summary: Option<ParentMessageSummaryRecord>,
}

/// Wire-compatible handoff summary matching `components.schemas.HandoffSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffSummaryRecord {
    pub handoff_id: String,
    pub turn_id: String,
    pub room_id: String,
    pub requester_principal_id: String,
    pub target_principal_id: String,
    pub task: String,
    pub parent_run_id: String,
    pub originating_message_id: String,
    pub child_run_id: Option<String>,
    pub result_contribution_id: Option<String>,
    pub hop_depth: u32,
    pub status: String,
    pub rejection_reason: Option<String>,
    pub created_at: String,
}

/// Wire-compatible missing contribution matching `components.schemas.MissingContribution`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingContributionRecord {
    pub principal_id: String,
    pub display_name: String,
    pub reason: String,
    pub detail: String,
}

/// Wire-compatible turn budget usage matching `components.schemas.TurnBudgetUsage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnBudgetUsageRecord {
    pub bot_replies_used: u32,
    pub max_bot_replies: u32,
    pub max_hop_depth_used: u32,
    pub max_handoff_hops: u32,
    pub runs_used: u32,
    pub max_runs: u32,
    pub tool_calls_used: u32,
    pub max_tool_calls: u32,
    pub tokens_used: u64,
    pub token_budget: u64,
    pub elapsed_ms: u64,
    pub run_timeout_seconds: u64,
}

/// Wire-compatible bot run matching `components.schemas.BotRun`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotRunRecord {
    pub run_id: String,
    pub turn_id: String,
    pub room_id: String,
    pub bot_principal_id: String,
    pub bot_display_name: String,
    pub status: String,
    pub revision: u64,
    pub execution_generation: u64,
    pub queue_position: Option<u64>,
    pub parent_run_id: Option<String>,
    pub hop_depth: u32,
    pub input_cutoff_seq: u64,
    pub contribution_id: Option<String>,
    pub failure_reason: Option<String>,
    pub tool_calls_used: u32,
    pub tokens_used: u64,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub created_at: String,
}

/// Compact square sigil entry matching `components.schemas.ThreadParticipantMark`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadParticipantMarkRecord {
    pub principal_id: String,
    pub callsign: String,
    pub mark: String,
    pub dissent: bool,
}

/// Server-computed Slack-style collapsed thread summary matching
/// `components.schemas.CollapsedThreadSummary` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollapsedThreadSummaryRecord {
    pub turn_id: String,
    pub trigger_contribution_id: String,
    pub synthesis_contribution_id: Option<String>,
    pub briefing_artifact_id: Option<String>,
    pub participant_marks: Vec<ThreadParticipantMarkRecord>,
    pub reply_count: u32,
    pub handoff_count: u32,
    pub dissent_count: u32,
    pub wall_time_ms: Option<u64>,
    pub convened_display: Option<String>,
    pub summary_label: String,
    pub status: String,
    pub default_collapsed: bool,
    pub dispatch_contribution_ids: Vec<String>,
}

/// Wire-compatible room turn matching `components.schemas.RoomTurn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomTurnRecord {
    pub turn_id: String,
    pub room_id: String,
    pub revision: u64,
    pub initiator_principal_id: String,
    pub trigger_contribution_id: String,
    pub root_contribution_id: String,
    pub status: String,
    pub input_cutoff_seq: u64,
    pub policy_revision: u64,
    pub roster_revision: u64,
    pub mandate_version_id: Option<String>,
    pub rebrief_of_artifact_id: Option<String>,
    pub planned_bot_principal_ids: Vec<String>,
    pub runs: Vec<BotRunRecord>,
    pub handoffs: Vec<HandoffSummaryRecord>,
    pub missing_contributions: Vec<MissingContributionRecord>,
    pub budget_usage: TurnBudgetUsageRecord,
    pub coordinator_synthesis_contribution_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub settled_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_time_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convened_display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_summary: Option<CollapsedThreadSummaryRecord>,
}

/// Computes the parallel wall-clock duration (in milliseconds) of a room turn
/// from trigger to settlement — strictly parallel span rather than naive sum
/// of specialist run latencies.
pub fn compute_parallel_wall_time_ms(
    created_at: &str,
    settled_at: Option<&str>,
    runs: &[BotRunRecord],
    budget_elapsed_ms: u64,
) -> u64 {
    if let Some(settled_raw) = settled_at {
        if let (Ok(created_dt), Ok(settled_dt)) = (
            DateTime::parse_from_rfc3339(created_at),
            DateTime::parse_from_rfc3339(settled_raw),
        ) {
            let span_ms = settled_dt
                .signed_duration_since(created_dt)
                .num_milliseconds();
            if span_ms > 0 {
                return u64::try_from(span_ms).unwrap_or(0);
            }
        }
    }

    let mut min_start_ms: Option<i64> = None;
    let mut max_end_ms: Option<i64> = None;
    for run in runs {
        if let (Some(s_raw), Some(e_raw)) = (run.started_at.as_deref(), run.completed_at.as_deref())
        {
            if let (Ok(s_dt), Ok(e_dt)) = (
                DateTime::parse_from_rfc3339(s_raw),
                DateTime::parse_from_rfc3339(e_raw),
            ) {
                let s_ms = s_dt.timestamp_millis();
                let e_ms = e_dt.timestamp_millis();
                min_start_ms = Some(min_start_ms.map_or(s_ms, |prev| prev.min(s_ms)));
                max_end_ms = Some(max_end_ms.map_or(e_ms, |prev| prev.max(e_ms)));
            }
        }
    }
    if let (Some(start_ms), Some(end_ms)) = (min_start_ms, max_end_ms) {
        let span_ms = end_ms.saturating_sub(start_ms);
        if span_ms > 0 {
            return u64::try_from(span_ms).unwrap_or(0);
        }
    }

    budget_elapsed_ms
}

/// Formats a parallel wall-clock duration as a server-authored convening label
/// matching `CollapsedThreadSummary.convened_display` (max 80 chars).
pub fn format_convened_display(wall_time_ms: u64) -> String {
    if wall_time_ms >= 10_000 && wall_time_ms % 1_000 == 0 {
        format!("Convened in {}s", wall_time_ms / 1_000)
    } else {
        let tenths = (wall_time_ms.saturating_add(50)) / 100;
        let whole = tenths / 10;
        let frac = tenths % 10;
        if whole >= 10 && frac == 0 {
            format!("Convened in {whole}s")
        } else {
            format!("Convened in {whole}.{frac}s")
        }
    }
}

/// Formats a server-authored collapsed thread summary label matching
/// `CollapsedThreadSummary.summary_label` (max 160 chars).
pub fn format_thread_summary_label(reply_count: u32, handoff_count: u32) -> String {
    let replies = if reply_count == 1 {
        "1 specialist reply".to_owned()
    } else {
        format!("{reply_count} specialist replies")
    };
    if handoff_count == 0 {
        replies
    } else if handoff_count == 1 {
        format!("{replies} + 1 handoff")
    } else {
        format!("{replies} + {handoff_count} handoffs")
    }
}

/// Derives a compact `ThreadParticipantMarkRecord` from a specialist's principal
/// identifier, display name, and dissent flag.
pub fn derive_participant_mark(
    principal_id: &str,
    display_name: &str,
    dissent: bool,
) -> ThreadParticipantMarkRecord {
    let trimmed = display_name.trim();
    let callsign_raw = if trimmed.is_empty() {
        principal_id.to_ascii_uppercase()
    } else {
        trimmed.to_ascii_uppercase()
    };
    let callsign: String = callsign_raw.chars().take(24).collect();
    let mark = callsign
        .chars()
        .find(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "B".to_owned());
    ThreadParticipantMarkRecord {
        principal_id: principal_id.to_owned(),
        callsign,
        mark,
        dissent,
    }
}

/// Builds a server-computed [`CollapsedThreadSummaryRecord`] for a coordinated
/// `@desk` or multi-bot specialist turn.
#[allow(clippy::too_many_arguments)]
pub fn build_collapsed_thread_summary(
    turn_id: &str,
    trigger_contribution_id: &str,
    synthesis_contribution_id: Option<String>,
    briefing_artifact_id: Option<String>,
    status: &str,
    runs: &[BotRunRecord],
    handoffs: &[HandoffSummaryRecord],
    dissent_by_principal: &BTreeMap<String, bool>,
    dispatch_contribution_ids: Vec<String>,
    wall_time_ms: u64,
) -> CollapsedThreadSummaryRecord {
    let mut seen_principals = BTreeSet::new();
    let mut participant_marks = Vec::new();
    for run in runs {
        if let Some(synth_id) = synthesis_contribution_id.as_deref() {
            if run.contribution_id.as_deref() == Some(synth_id) && runs.len() > 1 {
                continue;
            }
        }
        if seen_principals.insert(run.bot_principal_id.clone()) {
            let dissent = dissent_by_principal
                .get(&run.bot_principal_id)
                .copied()
                .unwrap_or(false);
            participant_marks.push(derive_participant_mark(
                &run.bot_principal_id,
                &run.bot_display_name,
                dissent,
            ));
        }
    }

    let mut dedup_dispatches = Vec::with_capacity(dispatch_contribution_ids.len());
    let mut seen_dispatches = BTreeSet::new();
    for cid in dispatch_contribution_ids {
        if synthesis_contribution_id.as_deref() == Some(cid.as_str()) {
            continue;
        }
        if seen_dispatches.insert(cid.clone()) {
            dedup_dispatches.push(cid);
        }
    }

    let reply_count = u32::try_from(dedup_dispatches.len()).unwrap_or(u32::MAX);
    let handoff_count = u32::try_from(handoffs.len()).unwrap_or(u32::MAX);
    let dissent_count = u32::try_from(participant_marks.iter().filter(|mark| mark.dissent).count())
        .unwrap_or(u32::MAX);

    CollapsedThreadSummaryRecord {
        turn_id: turn_id.to_owned(),
        trigger_contribution_id: trigger_contribution_id.to_owned(),
        synthesis_contribution_id,
        briefing_artifact_id,
        participant_marks,
        reply_count,
        handoff_count,
        dissent_count,
        wall_time_ms: Some(wall_time_ms),
        convened_display: Some(format_convened_display(wall_time_ms)),
        summary_label: format_thread_summary_label(reply_count, handoff_count),
        status: status.to_owned(),
        default_collapsed: true,
        dispatch_contribution_ids: dedup_dispatches,
    }
}

/// Returns `true` when a turn has stored `convened_via_desk` metadata in `resource_states`.
pub async fn load_turn_convened_via_desk_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    turn_id: &str,
) -> Result<bool, sqlx::Error> {
    let resource_id = format!("turnmeta_{turn_id}");
    let raw: Option<String> = sqlx::query_scalar(
        "SELECT state_json FROM resource_states WHERE room_id = ? AND resource_id = ?",
    )
    .bind(room_id.as_str())
    .bind(&resource_id)
    .fetch_optional(conn)
    .await?;
    let Some(state_json) = raw else {
        return Ok(false);
    };
    let parsed: serde_json::Value = match serde_json::from_str(&state_json) {
        Ok(val) => val,
        Err(_) => return Ok(false),
    };
    Ok(parsed.get("kind").and_then(serde_json::Value::as_str)
        == Some(TURN_THREAD_METADATA_RESOURCE_KIND)
        && parsed
            .get("convened_via_desk")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false))
}

/// Wire-compatible contribution matching `components.schemas.Contribution`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContributionRecord {
    pub contribution_id: String,
    pub room_id: String,
    pub order: u64,
    pub author: PrincipalSummaryRecord,
    pub kind: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub status: String,
    pub stance: Option<String>,
    pub revision: u64,
    pub created_at: String,
    pub evidence_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linked_contribution_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_display: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dissent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    pub root_contribution_id: Option<String>,
    pub parent_contribution_id: Option<String>,
    pub audience: Vec<PrincipalSummaryRecord>,
    pub addressed_principal_ids: Vec<String>,
    pub turn_id: Option<String>,
    pub bot_run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HandoffSummaryRecord>,
    pub pinned_by_me: bool,
    pub pinned_in_room: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_collapsed_thread: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_briefing_artifact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub humans_only: Option<bool>,
}

/// Wire-compatible commit response matching `components.schemas.RoomMessageCreateResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMessageCreateResultRecord {
    pub contribution: ContributionRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<RoomTurnRecord>,
    pub room_revision: u64,
    pub watermark: WatermarkRecord,
    pub idempotent_replay: bool,
}

/// Wire-compatible message list matching `components.schemas.RoomMessageList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMessageListRecord {
    pub room_id: String,
    pub history_visible_from_seq: u64,
    pub items: Vec<ContributionRecord>,
    pub next_cursor: Option<String>,
    pub total_visible: u64,
    pub watermark: WatermarkRecord,
}

/// Closed `RebriefDeltaRow.field_key` vocabulary matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RebriefDeltaFieldKey {
    Mandate,
    Stance,
    Move,
    Window,
    CapBreach,
    Dissent,
}

impl RebriefDeltaFieldKey {
    /// Canonical row order rendered in inline re-brief comparison tables.
    pub const ALL: [Self; 6] = [
        Self::Mandate,
        Self::Stance,
        Self::Move,
        Self::Window,
        Self::CapBreach,
        Self::Dissent,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mandate => "mandate",
            Self::Stance => "stance",
            Self::Move => "move",
            Self::Window => "window",
            Self::CapBreach => "cap_breach",
            Self::Dissent => "dissent",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Mandate => "Mandate",
            Self::Stance => "Stance",
            Self::Move => "Move",
            Self::Window => "Window",
            Self::CapBreach => "Cap breach",
            Self::Dissent => "Dissent",
        }
    }
}

/// Wire-compatible delta row matching `components.schemas.RebriefDeltaRow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebriefDeltaRowRecord {
    pub field_key: RebriefDeltaFieldKey,
    pub field_label: String,
    pub previous_value: String,
    pub current_value: String,
    pub changed: bool,
    pub delta_badge: Option<String>,
}

/// Wire-compatible re-brief comparison summary matching
/// `components.schemas.RebriefComparisonSummary` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebriefComparisonSummaryRecord {
    pub comparison_id: String,
    pub room_id: String,
    pub previous_briefing_artifact_id: String,
    pub current_briefing_artifact_id: String,
    pub previous_version: u64,
    pub current_version: u64,
    pub mandate_artifact_id: String,
    pub rows: Vec<RebriefDeltaRowRecord>,
    pub created_at: String,
}

impl RebriefComparisonSummaryRecord {
    /// Looks up one delta row by its closed `field_key`.
    pub fn row(&self, field_key: RebriefDeltaFieldKey) -> Option<&RebriefDeltaRowRecord> {
        self.rows.iter().find(|row| row.field_key == field_key)
    }

    /// Returns all `field_key` entries whose value changed between `v(N-1)` and `vN`.
    pub fn changed_field_keys(&self) -> Vec<RebriefDeltaFieldKey> {
        self.rows
            .iter()
            .filter(|row| row.changed)
            .map(|row| row.field_key)
            .collect()
    }

    /// True when at least one row changed between `v(N-1)` and `vN`.
    pub fn has_changes(&self) -> bool {
        self.rows.iter().any(|row| row.changed)
    }
}

/// Immutable briefing version persisted per version (`v1`, `v2`, ...) so prior
/// briefing artifacts are never overwritten or deleted when publishing `vN`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefingVersionRecord {
    pub artifact_id: String,
    pub room_id: String,
    pub version: u64,
    pub mandate_artifact_id: String,
    pub supersedes_briefing_artifact_id: Option<String>,
    pub mandate_summary: String,
    pub risk_band: Option<String>,
    pub stance_label: String,
    pub move_summary: String,
    pub window_label: String,
    pub cap_breach_summary: String,
    pub cap_over_tenths_pct: Option<i64>,
    pub dissent_summary: String,
    pub created_at: String,
}

/// Command to durably publish a new immutable briefing version (`vN`) while
/// preserving `v(N-1)` and computing the row-aligned `RebriefComparisonSummaryRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishBriefingVersionCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub artifact_id: String,
    pub mandate_artifact_id: String,
    pub mandate_summary: String,
    pub risk_band: Option<String>,
    pub stance_label: String,
    pub move_summary: String,
    pub window_label: String,
    pub cap_breach_summary: String,
    pub cap_over_tenths_pct: Option<i64>,
    pub dissent_summary: String,
    pub now: String,
}

/// Outcome of publishing a versioned briefing artifact in [`MessageStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishBriefingVersionResult {
    pub briefing: BriefingVersionRecord,
    pub comparison: Option<RebriefComparisonSummaryRecord>,
}

/// Computes a deterministic, row-aligned [`RebriefComparisonSummaryRecord`]
/// (`v(N-1) -> vN`) matching `contracts/openapi.yaml` without mutating either
/// briefing record.
pub fn compute_rebrief_comparison_summary_record(
    previous: &BriefingVersionRecord,
    current: &BriefingVersionRecord,
    created_at: &str,
) -> Result<RebriefComparisonSummaryRecord, MessageStoreError> {
    parse_utc_epoch_secs(created_at)?;
    if previous.room_id != current.room_id {
        return Err(validation_error(
            "room_id",
            "cross_room_comparison",
            "Re-brief comparison requires both briefings to belong to the same room.",
        ));
    }
    if !is_contract_identifier(&current.room_id)
        || !is_contract_identifier(&previous.artifact_id)
        || !is_contract_identifier(&current.artifact_id)
        || !is_contract_identifier(&current.mandate_artifact_id)
    {
        return Err(validation_error(
            "artifact_id",
            "invalid_identifier",
            "Briefing and mandate identifiers must match the contract identifier pattern.",
        ));
    }
    if previous.artifact_id == current.artifact_id {
        return Err(validation_error(
            "current_briefing_artifact_id",
            "duplicate_artifact",
            "Current briefing artifact identifier must differ from the previous briefing.",
        ));
    }
    if previous.version < 1 || current.version < 2 || current.version <= previous.version {
        return Err(validation_error(
            "current_version",
            "invalid_version_order",
            "Re-brief comparison requires previous_version >= 1 and current_version >= 2 > previous_version.",
        ));
    }

    let comparison_id = derive_rebrief_comparison_id(
        &current.room_id,
        &previous.artifact_id,
        &current.artifact_id,
        &current.mandate_artifact_id,
        previous.version,
        current.version,
    );

    let rows = vec![
        build_store_delta_row(
            RebriefDeltaFieldKey::Mandate,
            &previous.mandate_summary,
            &current.mandate_summary,
            store_mandate_delta_badge(previous.risk_band.as_deref(), current.risk_band.as_deref()),
        ),
        build_store_delta_row(
            RebriefDeltaFieldKey::Stance,
            &previous.stance_label,
            &current.stance_label,
            "stance shifted".to_owned(),
        ),
        build_store_delta_row(
            RebriefDeltaFieldKey::Move,
            &previous.move_summary,
            &current.move_summary,
            "sizing updated".to_owned(),
        ),
        build_store_delta_row(
            RebriefDeltaFieldKey::Window,
            &previous.window_label,
            &current.window_label,
            "timing shifted".to_owned(),
        ),
        build_store_delta_row(
            RebriefDeltaFieldKey::CapBreach,
            &previous.cap_breach_summary,
            &current.cap_breach_summary,
            store_cap_breach_delta_badge(previous.cap_over_tenths_pct, current.cap_over_tenths_pct),
        ),
        build_store_delta_row(
            RebriefDeltaFieldKey::Dissent,
            &previous.dissent_summary,
            &current.dissent_summary,
            "dissent updated".to_owned(),
        ),
    ];

    Ok(RebriefComparisonSummaryRecord {
        comparison_id,
        room_id: current.room_id.clone(),
        previous_briefing_artifact_id: previous.artifact_id.clone(),
        current_briefing_artifact_id: current.artifact_id.clone(),
        previous_version: previous.version,
        current_version: current.version,
        mandate_artifact_id: current.mandate_artifact_id.clone(),
        rows,
        created_at: created_at.to_owned(),
    })
}

// ============================================================================
// Commands
// ============================================================================

/// Read-only preview command for `POST /api/v1/rooms/{room_id}/messages/preview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewMessageCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub body: String,
    pub parent_contribution_id: Option<ContributionId>,
    pub addressing: AddressingSelection,
    pub active_display_filter_principal_ids: Vec<PrincipalId>,
    pub now: String,
}

/// Atomic message creation command for `POST /api/v1/rooms/{room_id}/messages`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateMessageCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub body: String,
    pub parent_contribution_id: Option<ContributionId>,
    pub addressing: AddressingSelection,
    pub starter_id: Option<String>,
    pub expected_roster_revision: u64,
    pub expected_policy_revision: u64,
    pub idempotency_key: IdempotencyKey,
    pub now: String,
}

/// History-bounded list query for `GET /api/v1/rooms/{room_id}/messages`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListMessagesQuery {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub root_contribution_id: Option<ContributionId>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    pub now: String,
}

/// Bot dispatch or synthesis persistence command (R007, R011, R015).
///
/// Bot messages preserve one-level root/parent threading and never schedule
/// new turns or bot runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistBotMessageCommand {
    pub room_id: RoomId,
    pub bot_principal_id: PrincipalId,
    pub kind: BotContributionKind,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub stance: Option<ContributionStance>,
    pub dissent: bool,
    pub evidence_ids: Vec<String>,
    pub linked_contribution_ids: Vec<ContributionId>,
    pub latency_ms: Option<u64>,
    pub latency_display: Option<String>,
    pub query: Option<String>,
    pub parent_contribution_id: Option<ContributionId>,
    pub turn_id: Option<String>,
    pub bot_run_id: Option<String>,
    pub handoff_id: Option<String>,
    pub now: String,
}

/// Kind of bot contribution (`dispatch` or `synthesis`, R015).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BotContributionKind {
    Dispatch,
    Synthesis,
}

impl BotContributionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dispatch => "dispatch",
            Self::Synthesis => "synthesis",
        }
    }
}

/// Server-authored stance label for bot dispatches (R015).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContributionStance {
    Supports,
    Challenges,
    Neutral,
}

impl ContributionStance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Supports => "supports",
            Self::Challenges => "challenges",
            Self::Neutral => "neutral",
        }
    }
}

/// Durable store handle for threaded room messages, previews and atomic commits.
#[derive(Debug, Clone)]
pub struct MessageStore {
    pool: SqlitePool,
}

impl MessageStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Computes an authoritative read-only addressing preview separating
    /// `audience` from `responders` without mutating any room state (R008).
    pub async fn preview_message(
        &self,
        command: PreviewMessageCommand,
    ) -> Result<RoomMessagePreviewRecord, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        validate_message_body(&command.body)?;
        validate_addressing_selection(&command.addressing)?;
        validate_unique_principal_list(
            &command.active_display_filter_principal_ids,
            "active_display_filter_principal_ids",
        )?;

        let mut conn = self.pool.acquire().await?;
        let state = load_room_state_tx(&mut conn, &command.room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let roster = load_domain_roster_tx(&mut conn, &command.room_id).await?;

        // Enforce active membership + write/initiate-turn authorization BEFORE
        // revealing roster or parent metadata.
        authorize_sender_for_write(
            &roster,
            &command.actor_principal_id,
            effective_status,
            RoomAction::InitiateTurn,
        )?;

        let sender_boundary = roster
            .iter()
            .find(|m| m.principal_id() == &command.actor_principal_id)
            .map(|m| m.history_boundary().clone())
            .ok_or(MessageStoreError::Forbidden)?;

        let parent_summary = match command.parent_contribution_id.as_ref() {
            Some(parent_id) => {
                let parent = load_parent_message_tx(&mut conn, &command.room_id, parent_id)
                    .await?
                    .ok_or(MessageStoreError::NotFound)?;
                Some(project_parent_summary(&parent, &sender_boundary)?)
            }
            None => None,
        };

        let policy = build_domain_room_policy(&state)?;
        resolve_preview_read_only(
            &command.room_id,
            &state,
            &policy,
            &roster,
            now_epoch,
            &command.actor_principal_id,
            &command.body,
            &command.addressing,
            &command.active_display_filter_principal_ids,
            parent_summary,
        )
    }

    /// Atomically persists a human message, one-level thread links, optional
    /// scheduling intent (`Turn` + queued `BotRun` rows), FTS5 search document,
    /// idempotency receipt and durable events in one `BEGIN IMMEDIATE`
    /// transaction (R007, R008, R009, R010).
    pub async fn create_message(
        &self,
        command: CreateMessageCommand,
    ) -> Result<RoomMessageCreateResultRecord, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        validate_message_body(&command.body)?;
        validate_addressing_selection(&command.addressing)?;
        if let Some(starter_id) = command.starter_id.as_deref() {
            if !is_contract_identifier(starter_id) {
                return Err(validation_error(
                    "starter_id",
                    "invalid_identifier",
                    "Starter identifier must match the contract identifier pattern.",
                ));
            }
        }

        let fingerprint = fingerprint_create_message(&command);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let state = load_room_state_tx(&mut tx, &command.room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let roster = load_domain_roster_tx(&mut tx, &command.room_id).await?;

        // Reject outsiders, removed members, viewers, bots, and archived/expired
        // rooms before idempotency replay or revision checks.
        authorize_sender_for_write(
            &roster,
            &command.actor_principal_id,
            effective_status,
            RoomAction::InitiateTurn,
        )?;

        if let Some(existing) = load_record(
            &mut tx,
            &command.actor_principal_id,
            OP_ROOM_MESSAGE_CREATE,
            &command.idempotency_key,
        )
        .await?
        {
            if existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice()
                || existing.room_id != command.room_id.as_str()
            {
                return Err(MessageStoreError::Conflict {
                    code: RoomConflictCode::ConflictingIdempotencyKey,
                });
            }
            let receipt_json = load_receipt_json(&mut tx, &command.room_id, &existing.resource_id)
                .await?
                .ok_or(MessageStoreError::CorruptData(
                    "idempotency message receipt missing",
                ))?;
            let mut result: RoomMessageCreateResultRecord = serde_json::from_str(&receipt_json)
                .map_err(|_| {
                    MessageStoreError::CorruptData("invalid message idempotency receipt")
                })?;
            result.idempotent_replay = true;
            tx.commit().await?;
            return Ok(result);
        }

        // Optimistic concurrency guards fail closed before addressing resolution
        // so recipients never broaden silently after roster or policy drift.
        if command.expected_roster_revision != state.roster_revision {
            return Err(MessageStoreError::Conflict {
                code: RoomConflictCode::StaleRosterRevision,
            });
        }
        if command.expected_policy_revision != state.policy_revision {
            return Err(MessageStoreError::Conflict {
                code: RoomConflictCode::StalePolicyRevision,
            });
        }

        let policy = build_domain_room_policy(&state)?;
        let domain_request = AddressingPreviewRequest {
            room_id: command.room_id.clone(),
            sender_principal_id: command.actor_principal_id.clone(),
            body: command.body.clone(),
            addressing: command.addressing.clone(),
            expected_roster_revision: None,
            expected_policy_revision: None,
            active_display_filter_principal_ids: Vec::new(),
        };
        let resolved = resolve_addressing_preview(&policy, &roster, now_epoch, &domain_request)
            .map_err(map_addressing_error)?;

        let responder_count = u32::try_from(resolved.responders.len()).unwrap_or(u32::MAX);
        if responder_count > policy.execution_limits().max_runs_per_turn() {
            return Err(MessageStoreError::Conflict {
                code: RoomConflictCode::BudgetExceeded,
            });
        }

        let parent_ref = match command.parent_contribution_id.as_ref() {
            Some(parent_id) => {
                let parent = load_parent_message_tx(&mut tx, &command.room_id, parent_id)
                    .await?
                    .ok_or(MessageStoreError::NotFound)?;
                Some(parent_row_to_domain_ref(&command.room_id, &parent)?)
            }
            None => None,
        };

        let contribution_id = derive_contribution_id(
            &mut tx,
            &command.room_id,
            &command.actor_principal_id,
            &command.idempotency_key,
        )
        .await?;
        let thread_link =
            resolve_thread_link(&contribution_id, &command.room_id, parent_ref.as_ref())
                .map_err(map_addressing_error)?;

        // SQLite `room_messages` stores NULL for root_contribution_id when
        // parent_contribution_id is NULL (root message) and preserves the
        // original thread root for all replies and replies-to-replies (D008).
        let (stored_root_id, stored_parent_id) = match thread_link.parent_contribution_id.as_ref() {
            Some(parent_id) => (
                Some(thread_link.root_contribution_id.as_str().to_owned()),
                Some(parent_id.as_str().to_owned()),
            ),
            None => (None, None),
        };
        let turn_root_id = thread_link.root_contribution_id.as_str().to_owned();

        let (room_revision, msg_room_seq) =
            advance_room_head(&mut tx, &command.room_id, true).await?;
        let message_order = next_message_order_tx(&mut tx, &command.room_id).await?;

        let audience_summaries: Vec<PrincipalSummaryRecord> = resolved
            .audience
            .iter()
            .map(|r| PrincipalSummaryRecord {
                principal_id: r.principal_id.as_str().to_owned(),
                kind: principal_kind_str(r.kind).to_owned(),
                display_name: r.display_name.clone(),
                handle: Some(format!("@{}", r.handle)),
            })
            .collect();
        let addressed_principal_ids: Vec<String> = resolved
            .responders
            .iter()
            .map(|r| r.principal_id.as_str().to_owned())
            .collect();

        let audience_json = serde_json::to_string(&audience_summaries)
            .map_err(|_| MessageStoreError::CorruptData("failed to serialize message audience"))?;
        let addressed_json = serde_json::to_string(&addressed_principal_ids).map_err(|_| {
            MessageStoreError::CorruptData("failed to serialize addressed_principal_ids")
        })?;

        let author_summary = roster
            .iter()
            .find(|m| m.principal_id() == &command.actor_principal_id)
            .map(|m| PrincipalSummaryRecord {
                principal_id: m.principal_id().as_str().to_owned(),
                kind: principal_kind_str(m.kind()).to_owned(),
                display_name: m.display_name().to_owned(),
                handle: Some(format!("@{}", m.handle())),
            })
            .ok_or(MessageStoreError::Forbidden)?;

        sqlx::query(
            "INSERT INTO room_messages ( \
                 contribution_id, room_id, room_seq, message_order, revision, \
                 author_principal_id, contribution_kind, title, body, summary, status, \
                 stance, root_contribution_id, parent_contribution_id, addressing_mode, \
                 audience_json, addressed_principal_ids_json, turn_id, bot_run_id, \
                 handoff_id, starter_id, created_at \
             ) VALUES (?, ?, ?, ?, 1, ?, 'message', '', ?, '', 'filed', NULL, ?, ?, ?, ?, ?, NULL, NULL, NULL, ?, ?)",
        )
        .bind(contribution_id.as_str())
        .bind(command.room_id.as_str())
        .bind(msg_room_seq)
        .bind(message_order)
        .bind(command.actor_principal_id.as_str())
        .bind(&command.body)
        .bind(stored_root_id.as_deref())
        .bind(stored_parent_id.as_deref())
        .bind(command.addressing.mode.as_str())
        .bind(&audience_json)
        .bind(&addressed_json)
        .bind(command.starter_id.as_deref())
        .bind(&command.now)
        .execute(&mut *tx)
        .await?;

        insert_message_search_document(
            &mut tx,
            &command.room_id,
            contribution_id.as_str(),
            msg_room_seq,
            Some(command.actor_principal_id.as_str()),
            &author_summary.display_name,
            "",
            &command.body,
            &command.now,
        )
        .await?;

        // Schedule atomic turn + queued bot runs only when eligible bots were addressed.
        let mut final_event_seq = msg_room_seq;
        let mut scheduled_turn: Option<RoomTurnRecord> = None;
        let mut scheduled_turn_id: Option<String> = None;

        if !resolved.responders.is_empty() {
            let turn_id = derive_turn_id(
                &mut tx,
                &command.room_id,
                contribution_id.as_str(),
                &command.idempotency_key,
            )
            .await?;

            let mandate_version_id: Option<String> = sqlx::query_scalar(
                "SELECT artifact_id FROM room_mandate_versions \
                 WHERE room_id = ? AND status = 'current' \
                 ORDER BY version DESC LIMIT 1",
            )
            .bind(command.room_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;

            let limits = policy.execution_limits();
            let planned_count_u32 = u32::try_from(resolved.responders.len()).unwrap_or(u32::MAX);
            let planned_json = serde_json::to_string(&addressed_principal_ids).map_err(|_| {
                MessageStoreError::CorruptData("failed to serialize planned_bot_principal_ids")
            })?;

            sqlx::query(
                "INSERT INTO room_turns ( \
                     turn_id, room_id, revision, initiator_principal_id, \
                     trigger_contribution_id, root_contribution_id, status, \
                     input_cutoff_seq, policy_revision, roster_revision, \
                     mandate_version_id, rebrief_of_artifact_id, \
                     planned_bot_principal_ids_json, missing_contributions_json, \
                     max_bot_replies, max_handoff_hops, max_runs, max_tool_calls, \
                     token_budget, run_timeout_seconds, bot_replies_used, \
                     max_hop_depth_used, runs_used, tool_calls_used, tokens_used, \
                     elapsed_ms, coordinator_synthesis_contribution_id, \
                     created_at, updated_at, settled_at \
                 ) VALUES (?, ?, 1, ?, ?, ?, 'queued', ?, ?, ?, ?, NULL, ?, '[]', ?, ?, ?, ?, ?, ?, ?, 0, ?, 0, 0, 0, NULL, ?, ?, NULL)",
            )
            .bind(&turn_id)
            .bind(command.room_id.as_str())
            .bind(command.actor_principal_id.as_str())
            .bind(contribution_id.as_str())
            .bind(&turn_root_id)
            .bind(msg_room_seq)
            .bind(state.policy_revision as i64)
            .bind(state.roster_revision as i64)
            .bind(mandate_version_id.as_deref())
            .bind(&planned_json)
            .bind(i64::from(limits.max_bot_replies_per_message()))
            .bind(i64::from(limits.max_handoff_hops()))
            .bind(i64::from(limits.max_runs_per_turn()))
            .bind(i64::from(limits.max_tool_calls_per_turn()))
            .bind(limits.token_budget() as i64)
            .bind(limits.run_timeout_seconds() as i64)
            .bind(i64::from(planned_count_u32))
            .bind(i64::from(planned_count_u32))
            .bind(&command.now)
            .bind(&command.now)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE room_messages SET turn_id = ? WHERE contribution_id = ? AND room_id = ?",
            )
            .bind(&turn_id)
            .bind(contribution_id.as_str())
            .bind(command.room_id.as_str())
            .execute(&mut *tx)
            .await?;

            // Emit `message.created` at `msg_room_seq` with linked `turn_id`.
            ensure_room_scoped_resource(
                &mut tx,
                &command.room_id,
                contribution_id.as_str(),
                &command.now,
            )
            .await?;
            let message_event_payload = serde_json::json!({
                "contribution_id": contribution_id.as_str(),
                "order": non_neg_u64(message_order, "negative message_order")?,
                "author_principal_id": command.actor_principal_id.as_str(),
                "author_kind": "human",
                "contribution_kind": "message",
                "revision": 1,
                "root_contribution_id": stored_root_id,
                "parent_contribution_id": stored_parent_id,
                "turn_id": &turn_id,
                "addressed_principal_ids": &addressed_principal_ids,
            });
            append_durable_event(
                &mut tx,
                &command.room_id,
                msg_room_seq,
                "message.created",
                contribution_id.as_str(),
                1,
                "submission",
                Some(&command.actor_principal_id),
                &command.now,
                &message_event_payload,
            )
            .await?;

            // Emit `turn.updated` event.
            let (_, turn_event_seq) = advance_room_head(&mut tx, &command.room_id, false).await?;
            ensure_room_scoped_resource(&mut tx, &command.room_id, &turn_id, &command.now).await?;
            let turn_event_payload = serde_json::json!({
                "turn_id": &turn_id,
                "trigger_contribution_id": contribution_id.as_str(),
                "status": "queued",
                "revision": 1,
                "input_cutoff_seq": non_neg_u64(msg_room_seq, "negative room_seq")?,
                "missing_count": 0,
                "coordinator_synthesis_contribution_id": serde_json::Value::Null,
            });
            append_durable_event(
                &mut tx,
                &command.room_id,
                turn_event_seq,
                "turn.updated",
                &turn_id,
                1,
                "submission",
                Some(&command.actor_principal_id),
                &command.now,
                &turn_event_payload,
            )
            .await?;
            final_event_seq = turn_event_seq;

            let mut run_records = Vec::with_capacity(resolved.responders.len());
            for (idx, responder) in resolved.responders.iter().enumerate() {
                let run_id = derive_run_id(
                    &mut tx,
                    &command.room_id,
                    &turn_id,
                    responder.principal_id.as_str(),
                    idx as u32,
                )
                .await?;
                let queue_pos = next_bot_queue_position_tx(
                    &mut tx,
                    &command.room_id,
                    responder.principal_id.as_str(),
                )
                .await?;

                sqlx::query(
                    "INSERT INTO room_bot_runs ( \
                         run_id, turn_id, room_id, bot_principal_id, status, revision, \
                         execution_generation, queue_position, parent_run_id, hop_depth, \
                         input_cutoff_seq, contribution_id, failure_reason, \
                         tool_calls_used, tokens_used, started_at, completed_at, created_at \
                     ) VALUES (?, ?, ?, ?, 'queued', 1, 1, ?, NULL, 0, ?, NULL, NULL, 0, 0, NULL, NULL, ?)",
                )
                .bind(&run_id)
                .bind(&turn_id)
                .bind(command.room_id.as_str())
                .bind(responder.principal_id.as_str())
                .bind(queue_pos)
                .bind(msg_room_seq)
                .bind(&command.now)
                .execute(&mut *tx)
                .await?;

                let (_, run_event_seq) =
                    advance_room_head(&mut tx, &command.room_id, false).await?;
                ensure_room_scoped_resource(&mut tx, &command.room_id, &run_id, &command.now)
                    .await?;
                let run_event_payload = serde_json::json!({
                    "run_id": &run_id,
                    "turn_id": &turn_id,
                    "bot_principal_id": responder.principal_id.as_str(),
                    "status": "queued",
                    "revision": 1,
                    "execution_generation": 1,
                    "queue_position": non_neg_u64(queue_pos, "negative queue_position")?,
                    "contribution_id": serde_json::Value::Null,
                    "failure_reason": serde_json::Value::Null,
                });
                append_durable_event(
                    &mut tx,
                    &command.room_id,
                    run_event_seq,
                    "bot.run.updated",
                    &run_id,
                    1,
                    "submission",
                    Some(&command.actor_principal_id),
                    &command.now,
                    &run_event_payload,
                )
                .await?;
                final_event_seq = run_event_seq;

                run_records.push(BotRunRecord {
                    run_id,
                    turn_id: turn_id.clone(),
                    room_id: command.room_id.as_str().to_owned(),
                    bot_principal_id: responder.principal_id.as_str().to_owned(),
                    bot_display_name: responder.display_name.clone(),
                    status: "queued".to_owned(),
                    revision: 1,
                    execution_generation: 1,
                    queue_position: Some(non_neg_u64(queue_pos, "negative queue_position")?),
                    parent_run_id: None,
                    hop_depth: 0,
                    input_cutoff_seq: non_neg_u64(msg_room_seq, "negative room_seq")?,
                    contribution_id: None,
                    failure_reason: None,
                    tool_calls_used: 0,
                    tokens_used: 0,
                    started_at: None,
                    completed_at: None,
                    created_at: command.now.clone(),
                });
            }

            if resolved.convened_via_desk {
                let meta_resource_id = format!("turnmeta_{turn_id}");
                let meta_json = serde_json::json!({
                    "kind": TURN_THREAD_METADATA_RESOURCE_KIND,
                    "turn_id": &turn_id,
                    "convened_via_desk": true,
                })
                .to_string();
                ensure_room_scoped_resource(
                    &mut tx,
                    &command.room_id,
                    &meta_resource_id,
                    &command.now,
                )
                .await?;
                sqlx::query(
                    "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
                     VALUES (?, ?, 1, ?, ?) \
                     ON CONFLICT(resource_id) DO UPDATE SET state_json = excluded.state_json, updated_at = excluded.updated_at",
                )
                .bind(&meta_resource_id)
                .bind(command.room_id.as_str())
                .bind(&meta_json)
                .bind(&command.now)
                .execute(&mut *tx)
                .await?;
            }

            let is_collapsed_turn = resolved.convened_via_desk || addressed_principal_ids.len() > 1;
            let wall_time_ms = 0_u64;
            let convened_display = if is_collapsed_turn {
                Some(format_convened_display(wall_time_ms))
            } else {
                None
            };
            let thread_summary = if is_collapsed_turn {
                Some(build_collapsed_thread_summary(
                    &turn_id,
                    contribution_id.as_str(),
                    None,
                    None,
                    "queued",
                    &run_records,
                    &[],
                    &BTreeMap::new(),
                    Vec::new(),
                    wall_time_ms,
                ))
            } else {
                None
            };

            scheduled_turn = Some(RoomTurnRecord {
                turn_id: turn_id.clone(),
                room_id: command.room_id.as_str().to_owned(),
                revision: 1,
                initiator_principal_id: command.actor_principal_id.as_str().to_owned(),
                trigger_contribution_id: contribution_id.as_str().to_owned(),
                root_contribution_id: turn_root_id,
                status: "queued".to_owned(),
                input_cutoff_seq: non_neg_u64(msg_room_seq, "negative room_seq")?,
                policy_revision: state.policy_revision,
                roster_revision: state.roster_revision,
                mandate_version_id,
                rebrief_of_artifact_id: None,
                planned_bot_principal_ids: addressed_principal_ids.clone(),
                runs: run_records,
                handoffs: Vec::new(),
                missing_contributions: Vec::new(),
                budget_usage: TurnBudgetUsageRecord {
                    bot_replies_used: planned_count_u32,
                    max_bot_replies: limits.max_bot_replies_per_message(),
                    max_hop_depth_used: 0,
                    max_handoff_hops: limits.max_handoff_hops(),
                    runs_used: planned_count_u32,
                    max_runs: limits.max_runs_per_turn(),
                    tool_calls_used: 0,
                    max_tool_calls: limits.max_tool_calls_per_turn(),
                    tokens_used: 0,
                    token_budget: limits.token_budget(),
                    elapsed_ms: 0,
                    run_timeout_seconds: limits.run_timeout_seconds(),
                },
                coordinator_synthesis_contribution_id: None,
                created_at: command.now.clone(),
                updated_at: command.now.clone(),
                settled_at: None,
                wall_time_ms: Some(wall_time_ms),
                convened_display,
                thread_summary,
            });
            scheduled_turn_id = Some(turn_id);
        } else {
            // Unaddressed silent post (or human/viewer-only selection): emit
            // `message.created` with `turn_id = null` and schedule zero runs.
            ensure_room_scoped_resource(
                &mut tx,
                &command.room_id,
                contribution_id.as_str(),
                &command.now,
            )
            .await?;
            let message_event_payload = serde_json::json!({
                "contribution_id": contribution_id.as_str(),
                "order": non_neg_u64(message_order, "negative message_order")?,
                "author_principal_id": command.actor_principal_id.as_str(),
                "author_kind": "human",
                "contribution_kind": "message",
                "revision": 1,
                "root_contribution_id": stored_root_id,
                "parent_contribution_id": stored_parent_id,
                "turn_id": serde_json::Value::Null,
                "addressed_principal_ids": &addressed_principal_ids,
            });
            append_durable_event(
                &mut tx,
                &command.room_id,
                msg_room_seq,
                "message.created",
                contribution_id.as_str(),
                1,
                "submission",
                Some(&command.actor_principal_id),
                &command.now,
                &message_event_payload,
            )
            .await?;
        }

        sqlx::query("UPDATE room_settings SET updated_at = ? WHERE room_id = ?")
            .bind(&command.now)
            .bind(command.room_id.as_str())
            .execute(&mut *tx)
            .await?;

        let contribution = ContributionRecord {
            contribution_id: contribution_id.as_str().to_owned(),
            room_id: command.room_id.as_str().to_owned(),
            order: non_neg_u64(message_order, "negative message_order")?,
            author: author_summary,
            kind: "message".to_owned(),
            title: String::new(),
            summary: String::new(),
            body: command.body.clone(),
            status: "filed".to_owned(),
            stance: None,
            revision: 1,
            created_at: command.now.clone(),
            evidence_ids: Vec::new(),
            linked_contribution_ids: None,
            latency_ms: None,
            latency_display: None,
            dissent: None,
            query: None,
            root_contribution_id: stored_root_id,
            parent_contribution_id: stored_parent_id,
            audience: audience_summaries,
            addressed_principal_ids,
            turn_id: scheduled_turn_id,
            bot_run_id: None,
            handoff: None,
            pinned_by_me: false,
            pinned_in_room: false,
            in_collapsed_thread: Some(false),
            linked_briefing_artifact_id: None,
            humans_only: if command.addressing.humans_only {
                Some(true)
            } else {
                None
            },
        };

        let result = RoomMessageCreateResultRecord {
            contribution,
            turn: scheduled_turn,
            room_revision: non_neg_u64(room_revision, "negative room_revision")?,
            watermark: WatermarkRecord {
                event_seq: non_neg_u64(final_event_seq, "negative event_seq")?,
                captured_at: command.now.clone(),
            },
            idempotent_replay: false,
        };

        let receipt_id = derive_receipt_id(
            &command.room_id,
            &command.actor_principal_id,
            OP_ROOM_MESSAGE_CREATE,
            &command.idempotency_key,
        );
        store_receipt_and_idempotency(
            &mut tx,
            &command.room_id,
            &command.actor_principal_id,
            OP_ROOM_MESSAGE_CREATE,
            &command.idempotency_key,
            &fingerprint,
            &receipt_id,
            &result,
            room_revision,
            1,
            msg_room_seq,
            final_event_seq,
            &command.now,
        )
        .await?;

        tx.commit().await?;
        Ok(result)
    }

    /// Persists an attributed bot dispatch or coordinator synthesis message
    /// preserving one-level root/parent threading without replacing prior
    /// messages or scheduling new turns (R007, R011, R015).
    pub async fn persist_bot_message(
        &self,
        command: PersistBotMessageCommand,
    ) -> Result<ContributionRecord, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        validate_message_body(&command.body)?;
        for eid in &command.evidence_ids {
            if !is_contract_identifier(eid) {
                return Err(validation_error(
                    "evidence_ids",
                    "invalid_identifier",
                    "Evidence identifiers must match the contract identifier pattern.",
                ));
            }
        }
        for id_opt in [
            ("turn_id", command.turn_id.as_deref()),
            ("bot_run_id", command.bot_run_id.as_deref()),
            ("handoff_id", command.handoff_id.as_deref()),
        ] {
            if let Some(val) = id_opt.1 {
                if !is_contract_identifier(val) {
                    return Err(validation_error(
                        id_opt.0,
                        "invalid_identifier",
                        "Linked entity identifier must match the contract identifier pattern.",
                    ));
                }
            }
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state = load_room_state_tx(&mut tx, &command.room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let roster = load_domain_roster_tx(&mut tx, &command.room_id).await?;

        let bot_member = roster
            .iter()
            .find(|m| m.principal_id() == &command.bot_principal_id)
            .ok_or(MessageStoreError::Forbidden)?;
        if bot_member.kind() != PrincipalKind::Bot {
            return Err(MessageStoreError::Forbidden);
        }
        authorize_sender_for_write(
            &roster,
            &command.bot_principal_id,
            effective_status,
            RoomAction::PostMessage,
        )?;

        if let Some(turn_id) = command.turn_id.as_deref() {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_turns WHERE turn_id = ? AND room_id = ?)",
            )
            .bind(turn_id)
            .bind(command.room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            if !exists {
                return Err(MessageStoreError::NotFound);
            }
        }
        if let Some(run_id) = command.bot_run_id.as_deref() {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_bot_runs WHERE run_id = ? AND room_id = ?)",
            )
            .bind(run_id)
            .bind(command.room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            if !exists {
                return Err(MessageStoreError::NotFound);
            }
        }
        if let Some(handoff_id) = command.handoff_id.as_deref() {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_handoffs WHERE handoff_id = ? AND room_id = ?)",
            )
            .bind(handoff_id)
            .bind(command.room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            if !exists {
                return Err(MessageStoreError::NotFound);
            }
        }

        let parent_ref = match command.parent_contribution_id.as_ref() {
            Some(parent_id) => {
                let parent = load_parent_message_tx(&mut tx, &command.room_id, parent_id)
                    .await?
                    .ok_or(MessageStoreError::NotFound)?;
                Some(parent_row_to_domain_ref(&command.room_id, &parent)?)
            }
            None => None,
        };

        let (_, msg_room_seq) = advance_room_head(&mut tx, &command.room_id, true).await?;
        let message_order = next_message_order_tx(&mut tx, &command.room_id).await?;

        let contribution_id = derive_bot_contribution_id(
            &mut tx,
            &command.room_id,
            &command.bot_principal_id,
            msg_room_seq,
            message_order,
        )
        .await?;
        let thread_link =
            resolve_thread_link(&contribution_id, &command.room_id, parent_ref.as_ref())
                .map_err(map_addressing_error)?;
        let (stored_root_id, stored_parent_id) = match thread_link.parent_contribution_id.as_ref() {
            Some(parent_id) => (
                Some(thread_link.root_contribution_id.as_str().to_owned()),
                Some(parent_id.as_str().to_owned()),
            ),
            None => (None, None),
        };

        let audience_summaries: Vec<PrincipalSummaryRecord> = roster
            .iter()
            .filter(|m| m.is_active())
            .map(|m| PrincipalSummaryRecord {
                principal_id: m.principal_id().as_str().to_owned(),
                kind: principal_kind_str(m.kind()).to_owned(),
                display_name: m.display_name().to_owned(),
                handle: Some(format!("@{}", m.handle())),
            })
            .collect();
        let audience_json = serde_json::to_string(&audience_summaries)
            .map_err(|_| MessageStoreError::CorruptData("failed to serialize message audience"))?;

        let author_summary = PrincipalSummaryRecord {
            principal_id: bot_member.principal_id().as_str().to_owned(),
            kind: "bot".to_owned(),
            display_name: bot_member.display_name().to_owned(),
            handle: Some(format!("@{}", bot_member.handle())),
        };
        let stance_str = command.stance.map(ContributionStance::as_str);

        sqlx::query(
            "INSERT INTO room_messages ( \
                 contribution_id, room_id, room_seq, message_order, revision, \
                 author_principal_id, contribution_kind, title, body, summary, status, \
                 stance, root_contribution_id, parent_contribution_id, addressing_mode, \
                 audience_json, addressed_principal_ids_json, turn_id, bot_run_id, \
                 handoff_id, starter_id, created_at \
             ) VALUES (?, ?, ?, ?, 1, ?, ?, ?, ?, ?, 'filed', ?, ?, ?, 'default_policy', ?, '[]', ?, ?, ?, NULL, ?)",
        )
        .bind(contribution_id.as_str())
        .bind(command.room_id.as_str())
        .bind(msg_room_seq)
        .bind(message_order)
        .bind(command.bot_principal_id.as_str())
        .bind(command.kind.as_str())
        .bind(&command.title)
        .bind(&command.body)
        .bind(&command.summary)
        .bind(stance_str)
        .bind(stored_root_id.as_deref())
        .bind(stored_parent_id.as_deref())
        .bind(&audience_json)
        .bind(command.turn_id.as_deref())
        .bind(command.bot_run_id.as_deref())
        .bind(command.handoff_id.as_deref())
        .bind(&command.now)
        .execute(&mut *tx)
        .await?;

        insert_message_search_document(
            &mut tx,
            &command.room_id,
            contribution_id.as_str(),
            msg_room_seq,
            Some(command.bot_principal_id.as_str()),
            &author_summary.display_name,
            &command.title,
            &command.body,
            &command.now,
        )
        .await?;

        ensure_room_scoped_resource(
            &mut tx,
            &command.room_id,
            contribution_id.as_str(),
            &command.now,
        )
        .await?;

        let linked_ids: Vec<String> = command
            .linked_contribution_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        let dispatch_meta = StoredDispatchMetadata {
            evidence_ids: command.evidence_ids.clone(),
            linked_contribution_ids: linked_ids.clone(),
            latency_ms: command.latency_ms,
            latency_display: command.latency_display.clone(),
            dissent: command.dissent || command.stance == Some(ContributionStance::Challenges),
            query: command.query.clone(),
        };
        let meta_json = serde_json::to_string(&dispatch_meta).map_err(|_| {
            MessageStoreError::CorruptData("failed to serialize bot dispatch metadata")
        })?;
        sqlx::query(
            "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
             VALUES (?, ?, 1, ?, ?)",
        )
        .bind(contribution_id.as_str())
        .bind(command.room_id.as_str())
        .bind(&meta_json)
        .bind(&command.now)
        .execute(&mut *tx)
        .await?;

        let event_payload = serde_json::json!({
            "contribution_id": contribution_id.as_str(),
            "order": non_neg_u64(message_order, "negative message_order")?,
            "author_principal_id": command.bot_principal_id.as_str(),
            "author_kind": "bot",
            "contribution_kind": command.kind.as_str(),
            "revision": 1,
            "root_contribution_id": stored_root_id,
            "parent_contribution_id": stored_parent_id,
            "turn_id": command.turn_id,
            "addressed_principal_ids": [],
        });
        append_durable_event(
            &mut tx,
            &command.room_id,
            msg_room_seq,
            "message.created",
            contribution_id.as_str(),
            1,
            "mutation",
            Some(&command.bot_principal_id),
            &command.now,
            &event_payload,
        )
        .await?;

        sqlx::query("UPDATE room_settings SET updated_at = ? WHERE room_id = ?")
            .bind(&command.now)
            .bind(command.room_id.as_str())
            .execute(&mut *tx)
            .await?;

        let handoff = match command.handoff_id.as_deref() {
            Some(hid) => load_handoff_summary_tx(&mut tx, &command.room_id, hid).await?,
            None => None,
        };

        tx.commit().await?;

        let linked_opt = if linked_ids.is_empty() {
            None
        } else {
            Some(linked_ids)
        };
        let is_dissent = dispatch_meta.dissent;

        Ok(ContributionRecord {
            contribution_id: contribution_id.as_str().to_owned(),
            room_id: command.room_id.as_str().to_owned(),
            order: non_neg_u64(message_order, "negative message_order")?,
            author: author_summary,
            kind: command.kind.as_str().to_owned(),
            title: command.title,
            summary: command.summary,
            body: command.body,
            status: "filed".to_owned(),
            stance: stance_str.map(str::to_owned),
            revision: 1,
            created_at: command.now,
            evidence_ids: command.evidence_ids,
            linked_contribution_ids: linked_opt,
            latency_ms: command.latency_ms,
            latency_display: command.latency_display,
            dissent: Some(is_dissent),
            query: command.query,
            root_contribution_id: stored_root_id,
            parent_contribution_id: stored_parent_id,
            audience: audience_summaries,
            addressed_principal_ids: Vec::new(),
            turn_id: command.turn_id,
            bot_run_id: command.bot_run_id,
            handoff,
            pinned_by_me: false,
            pinned_in_room: false,
            in_collapsed_thread: None,
            linked_briefing_artifact_id: None,
            humans_only: None,
        })
    }

    /// Lists authorized threaded room messages strictly at or above the
    /// caller's `history_visible_from_seq`, optionally filtered by a thread's
    /// `root_contribution_id` and paginated via opaque cursor (R005, R007).
    pub async fn list_messages(
        &self,
        query: ListMessagesQuery,
    ) -> Result<RoomMessageListRecord, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(&query.now)?;
        let limit = match query.limit {
            None => DEFAULT_MESSAGE_LIST_LIMIT,
            Some(val) if (1..=MAX_MESSAGE_LIST_LIMIT).contains(&val) => val,
            Some(_) => {
                return Err(validation_error(
                    "limit",
                    "out_of_range",
                    "Message list limit must be between 1 and 200.",
                ));
            }
        };
        let after_order = match query.cursor.as_deref() {
            None => 0_i64,
            Some(raw) => parse_message_cursor(raw)?,
        };

        let mut conn = self.pool.acquire().await?;
        let state = load_room_state_tx(&mut conn, &query.room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let roster = load_domain_roster_tx(&mut conn, &query.room_id).await?;

        let caller = roster
            .iter()
            .find(|m| m.principal_id() == &query.actor_principal_id)
            .ok_or(MessageStoreError::Forbidden)?;
        caller
            .authorize(RoomAction::ReadPermittedContent, effective_status)
            .map_err(|err| match err {
                terminalq_domain::membership::MembershipError::RoomExpired => {
                    MessageStoreError::RoomExpired
                }
                _ => MessageStoreError::Forbidden,
            })?;

        let visible_from_seq = caller.history_boundary().visible_from_seq();
        let visible_from_i64 = i64::try_from(visible_from_seq)
            .map_err(|_| MessageStoreError::CorruptData("history_visible_from_seq overflow"))?;

        let total_visible_i64: i64 = match query.root_contribution_id.as_ref() {
            Some(root_id) => {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM room_messages \
                     WHERE room_id = ? AND room_seq >= ? \
                       AND (contribution_id = ? OR root_contribution_id = ?)",
                )
                .bind(query.room_id.as_str())
                .bind(visible_from_i64)
                .bind(root_id.as_str())
                .bind(root_id.as_str())
                .fetch_one(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM room_messages \
                     WHERE room_id = ? AND room_seq >= ?",
                )
                .bind(query.room_id.as_str())
                .bind(visible_from_i64)
                .fetch_one(&mut *conn)
                .await?
            }
        };

        let fetch_limit = i64::from(limit) + 1;
        let rows: Vec<MessageFullRow> = match query.root_contribution_id.as_ref() {
            Some(root_id) => {
                sqlx::query_as(
                    "SELECT m.contribution_id, m.room_id, m.message_order, m.revision, \
                            m.author_principal_id, p.kind AS author_kind, p.display_name AS author_display_name, \
                            rmd.handle AS author_handle, \
                            m.contribution_kind, m.title, m.body, m.summary, m.status, m.stance, \
                            m.root_contribution_id, m.parent_contribution_id, \
                            m.audience_json, m.addressed_principal_ids_json, \
                            m.turn_id, m.bot_run_id, m.handoff_id, m.created_at \
                     FROM room_messages m \
                     JOIN principals p ON p.id = m.author_principal_id \
                     LEFT JOIN room_member_details rmd \
                       ON rmd.room_id = m.room_id AND rmd.principal_id = m.author_principal_id \
                     WHERE m.room_id = ? AND m.room_seq >= ? \
                       AND (m.contribution_id = ? OR m.root_contribution_id = ?) \
                       AND m.message_order > ? \
                     ORDER BY m.message_order ASC \
                     LIMIT ?",
                )
                .bind(query.room_id.as_str())
                .bind(visible_from_i64)
                .bind(root_id.as_str())
                .bind(root_id.as_str())
                .bind(after_order)
                .bind(fetch_limit)
                .fetch_all(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_as(
                    "SELECT m.contribution_id, m.room_id, m.message_order, m.revision, \
                            m.author_principal_id, p.kind AS author_kind, p.display_name AS author_display_name, \
                            rmd.handle AS author_handle, \
                            m.contribution_kind, m.title, m.body, m.summary, m.status, m.stance, \
                            m.root_contribution_id, m.parent_contribution_id, \
                            m.audience_json, m.addressed_principal_ids_json, \
                            m.turn_id, m.bot_run_id, m.handoff_id, m.created_at \
                     FROM room_messages m \
                     JOIN principals p ON p.id = m.author_principal_id \
                     LEFT JOIN room_member_details rmd \
                       ON rmd.room_id = m.room_id AND rmd.principal_id = m.author_principal_id \
                     WHERE m.room_id = ? AND m.room_seq >= ? \
                       AND m.message_order > ? \
                     ORDER BY m.message_order ASC \
                     LIMIT ?",
                )
                .bind(query.room_id.as_str())
                .bind(visible_from_i64)
                .bind(after_order)
                .bind(fetch_limit)
                .fetch_all(&mut *conn)
                .await?
            }
        };

        let has_more = rows.len() > limit as usize;
        let page_rows = if has_more {
            &rows[..limit as usize]
        } else {
            &rows[..]
        };

        let mut items = Vec::with_capacity(page_rows.len());
        for row in page_rows {
            items.push(
                project_contribution_row(
                    &mut conn,
                    &query.room_id,
                    &query.actor_principal_id,
                    caller.history_boundary(),
                    row,
                )
                .await?,
            );
        }

        let next_cursor = if has_more {
            items.last().map(|last| format!("ord_{}", last.order))
        } else {
            None
        };

        Ok(RoomMessageListRecord {
            room_id: query.room_id.as_str().to_owned(),
            history_visible_from_seq: visible_from_seq,
            items,
            next_cursor,
            total_visible: non_neg_u64(total_visible_i64, "negative total_visible")?,
            watermark: WatermarkRecord {
                event_seq: state.last_event_sequence,
                captured_at: query.now,
            },
        })
    }

    /// Projects a parent message reference strictly through the caller's
    /// history boundary, omitting author metadata, text and citations whenever
    /// the parent precedes `history_visible_from_seq` (R005, R007).
    pub async fn project_parent_for_caller(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        parent_contribution_id: &ContributionId,
        now: &str,
    ) -> Result<ParentMessageSummaryRecord, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let state = load_room_state_tx(&mut conn, room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let roster = load_domain_roster_tx(&mut conn, room_id).await?;

        let caller = roster
            .iter()
            .find(|m| m.principal_id() == actor_principal_id)
            .ok_or(MessageStoreError::Forbidden)?;
        caller
            .authorize(RoomAction::ReadPermittedContent, effective_status)
            .map_err(|err| match err {
                terminalq_domain::membership::MembershipError::RoomExpired => {
                    MessageStoreError::RoomExpired
                }
                _ => MessageStoreError::Forbidden,
            })?;

        let parent = load_parent_message_tx(&mut conn, room_id, parent_contribution_id)
            .await?
            .ok_or(MessageStoreError::NotFound)?;
        project_parent_summary(&parent, caller.history_boundary())
    }

    /// Atomically publishes a new immutable briefing version (`vN`), preserving
    /// every prior briefing artifact (`v(N-1)`) verbatim and persisting a
    /// server-computed [`RebriefComparisonSummaryRecord`] whenever `v(N-1)` exists.
    pub async fn publish_briefing_version(
        &self,
        command: PublishBriefingVersionCommand,
    ) -> Result<PublishBriefingVersionResult, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        if !is_contract_identifier(&command.artifact_id) {
            return Err(validation_error(
                "artifact_id",
                "invalid_identifier",
                "Briefing artifact identifier must match the contract identifier pattern.",
            ));
        }
        if !is_contract_identifier(&command.mandate_artifact_id) {
            return Err(validation_error(
                "mandate_artifact_id",
                "invalid_identifier",
                "Mandate artifact identifier must match the contract identifier pattern.",
            ));
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state = load_room_state_tx(&mut tx, &command.room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let roster = load_domain_roster_tx(&mut tx, &command.room_id).await?;
        authorize_sender_for_write(
            &roster,
            &command.actor_principal_id,
            effective_status,
            RoomAction::InitiateTurn,
        )?;

        let mut existing_briefings: Vec<StoredRoomResourceEnvelope<BriefingVersionRecord>> =
            load_room_resources_by_kind(
                &mut tx,
                &command.room_id,
                REBRIEF_BRIEFING_RESOURCE_KIND,
                "corrupt briefing version record",
            )
            .await?;
        sort_briefing_envelopes(&mut existing_briefings);

        let prior = existing_briefings.last().cloned();
        let next_version = prior
            .as_ref()
            .map(|prev| prev.record.version.saturating_add(1))
            .unwrap_or(1);

        let briefing = BriefingVersionRecord {
            artifact_id: command.artifact_id.clone(),
            room_id: command.room_id.as_str().to_owned(),
            version: next_version,
            mandate_artifact_id: command.mandate_artifact_id.clone(),
            supersedes_briefing_artifact_id: prior
                .as_ref()
                .map(|prev| prev.record.artifact_id.clone()),
            mandate_summary: command.mandate_summary.trim().to_owned(),
            risk_band: command.risk_band.clone(),
            stance_label: command.stance_label.trim().to_owned(),
            move_summary: command.move_summary.trim().to_owned(),
            window_label: command.window_label.trim().to_owned(),
            cap_breach_summary: command.cap_breach_summary.trim().to_owned(),
            cap_over_tenths_pct: command.cap_over_tenths_pct,
            dissent_summary: command.dissent_summary.trim().to_owned(),
            created_at: command.now.clone(),
        };

        let published_seq = state.last_event_sequence;

        // Insert new briefing immutably without modifying or deleting v(N-1).
        insert_immutable_room_resource_state(
            &mut tx,
            &command.room_id,
            &briefing.artifact_id,
            "artifact_id",
            &StoredRoomResourceEnvelope {
                kind: REBRIEF_BRIEFING_RESOURCE_KIND.to_owned(),
                room_seq: published_seq,
                min_source_room_seq: None,
                record: briefing.clone(),
            },
            &command.now,
        )
        .await?;

        let comparison = match prior.as_ref() {
            Some(prev) => {
                let summary = compute_rebrief_comparison_summary_record(
                    &prev.record,
                    &briefing,
                    &command.now,
                )?;
                insert_immutable_room_resource_state(
                    &mut tx,
                    &command.room_id,
                    &summary.comparison_id,
                    "comparison_id",
                    &StoredRoomResourceEnvelope {
                        kind: REBRIEF_COMPARISON_RESOURCE_KIND.to_owned(),
                        room_seq: published_seq,
                        min_source_room_seq: Some(prev.room_seq.min(published_seq)),
                        record: summary.clone(),
                    },
                    &command.now,
                )
                .await?;
                Some(summary)
            }
            None => None,
        };

        tx.commit().await?;
        Ok(PublishBriefingVersionResult {
            briefing,
            comparison,
        })
    }

    /// Reads one immutable persisted briefing version (`v(N-1)` or `vN`) after
    /// enforcing room read authorization and the caller's history visibility boundary.
    pub async fn get_briefing_version(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        artifact_id: &str,
        now: &str,
    ) -> Result<BriefingVersionRecord, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        if !is_contract_identifier(artifact_id) {
            return Err(validation_error(
                "artifact_id",
                "invalid_identifier",
                "Briefing artifact identifier must match the contract identifier pattern.",
            ));
        }
        let mut conn = self.pool.acquire().await?;
        let boundary =
            authorize_reader_for_room(&mut conn, room_id, actor_principal_id, now_epoch).await?;
        let versions: Vec<StoredRoomResourceEnvelope<BriefingVersionRecord>> =
            load_room_resources_by_kind(
                &mut conn,
                room_id,
                REBRIEF_BRIEFING_RESOURCE_KIND,
                "corrupt briefing version record",
            )
            .await?;
        versions
            .into_iter()
            .find(|env| env.record.artifact_id == artifact_id && boundary.permits_seq(env.room_seq))
            .map(|env| env.record)
            .ok_or(MessageStoreError::NotFound)
    }

    /// Lists all immutable briefing versions persisted for a room visible within
    /// the caller's history boundary in ascending version order (`v1`, `v2`, ...).
    pub async fn list_briefing_versions(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        now: &str,
    ) -> Result<Vec<BriefingVersionRecord>, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let boundary =
            authorize_reader_for_room(&mut conn, room_id, actor_principal_id, now_epoch).await?;
        let mut versions: Vec<StoredRoomResourceEnvelope<BriefingVersionRecord>> =
            load_room_resources_by_kind(
                &mut conn,
                room_id,
                REBRIEF_BRIEFING_RESOURCE_KIND,
                "corrupt briefing version record",
            )
            .await?;
        sort_briefing_envelopes(&mut versions);
        Ok(versions
            .into_iter()
            .filter(|env| boundary.permits_seq(env.room_seq))
            .map(|env| env.record)
            .collect())
    }

    /// Lists all persisted [`RebriefComparisonSummaryRecord`] deltas visible within
    /// the caller's history boundary in ascending `(previous_version, current_version)` order.
    pub async fn list_rebrief_comparisons(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        now: &str,
    ) -> Result<Vec<RebriefComparisonSummaryRecord>, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let boundary =
            authorize_reader_for_room(&mut conn, room_id, actor_principal_id, now_epoch).await?;
        let mut summaries: Vec<StoredRoomResourceEnvelope<RebriefComparisonSummaryRecord>> =
            load_room_resources_by_kind(
                &mut conn,
                room_id,
                REBRIEF_COMPARISON_RESOURCE_KIND,
                "corrupt rebrief comparison record",
            )
            .await?;
        sort_comparison_envelopes(&mut summaries);
        Ok(summaries
            .into_iter()
            .filter(|env| {
                boundary.permits_seq(env.room_seq)
                    && env
                        .min_source_room_seq
                        .is_none_or(|min_seq| boundary.permits_seq(min_seq))
            })
            .map(|env| env.record)
            .collect())
    }

    /// Persists an externally computed [`RebriefComparisonSummaryRecord`]
    /// (for example from `terminalq-finance` inside `terminalq-api` `T906`)
    /// after validating all contract bounds, referenced briefing artifacts, and
    /// room write authorization.
    pub async fn persist_rebrief_comparison(
        &self,
        room_id: &RoomId,
        actor_principal_id: &PrincipalId,
        summary: &RebriefComparisonSummaryRecord,
        now: &str,
    ) -> Result<RebriefComparisonSummaryRecord, MessageStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        validate_rebrief_comparison_summary_record(room_id, summary)?;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state = load_room_state_tx(&mut tx, room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let roster = load_domain_roster_tx(&mut tx, room_id).await?;
        authorize_sender_for_write(
            &roster,
            actor_principal_id,
            effective_status,
            RoomAction::InitiateTurn,
        )?;

        let existing_briefings: Vec<StoredRoomResourceEnvelope<BriefingVersionRecord>> =
            load_room_resources_by_kind(
                &mut tx,
                room_id,
                REBRIEF_BRIEFING_RESOURCE_KIND,
                "corrupt briefing version record",
            )
            .await?;
        let prev_env = existing_briefings
            .iter()
            .find(|env| env.record.artifact_id == summary.previous_briefing_artifact_id)
            .ok_or_else(|| {
                validation_error(
                    "previous_briefing_artifact_id",
                    "unknown_briefing_artifact",
                    "Referenced previous briefing artifact does not exist in this room.",
                )
            })?;
        let curr_env = existing_briefings
            .iter()
            .find(|env| env.record.artifact_id == summary.current_briefing_artifact_id)
            .ok_or_else(|| {
                validation_error(
                    "current_briefing_artifact_id",
                    "unknown_briefing_artifact",
                    "Referenced current briefing artifact does not exist in this room.",
                )
            })?;

        let room_seq = state.last_event_sequence.max(curr_env.room_seq);
        let min_source_room_seq = prev_env.room_seq.min(curr_env.room_seq);

        insert_immutable_room_resource_state(
            &mut tx,
            room_id,
            &summary.comparison_id,
            "comparison_id",
            &StoredRoomResourceEnvelope {
                kind: REBRIEF_COMPARISON_RESOURCE_KIND.to_owned(),
                room_seq,
                min_source_room_seq: Some(min_source_room_seq),
                record: summary.clone(),
            },
            now,
        )
        .await?;

        tx.commit().await?;
        Ok(summary.clone())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRoomResourceEnvelope<T> {
    kind: String,
    #[serde(default)]
    room_seq: u64,
    #[serde(default)]
    min_source_room_seq: Option<u64>,
    record: T,
}

async fn authorize_reader_for_room(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    now_epoch: u64,
) -> Result<HistoryBoundary, MessageStoreError> {
    let state = load_room_state_tx(conn, room_id).await?;
    let effective_status = effective_room_status(&state, now_epoch)?;
    let roster = load_domain_roster_tx(conn, room_id).await?;
    let caller = roster
        .iter()
        .find(|m| m.principal_id() == actor_principal_id)
        .ok_or(MessageStoreError::Forbidden)?;
    caller
        .authorize(RoomAction::ReadPermittedContent, effective_status)
        .map_err(|err| match err {
            terminalq_domain::membership::MembershipError::RoomExpired => {
                MessageStoreError::RoomExpired
            }
            _ => MessageStoreError::Forbidden,
        })?;
    Ok(caller.history_boundary().clone())
}

async fn insert_immutable_room_resource_state<T: Serialize>(
    tx: &mut Transaction<'_, sqlx::Sqlite>,
    room_id: &RoomId,
    resource_id: &str,
    field_name: &'static str,
    envelope: &T,
    now: &str,
) -> Result<(), MessageStoreError> {
    let already_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM resources WHERE id = ? \
             UNION ALL \
             SELECT 1 FROM resource_states WHERE resource_id = ? \
         )",
    )
    .bind(resource_id)
    .bind(resource_id)
    .fetch_one(&mut **tx)
    .await?;
    if already_exists {
        return Err(validation_error(
            field_name,
            "duplicate_artifact",
            "Immutable artifact already exists and cannot be overwritten.",
        ));
    }

    ensure_room_scoped_resource(tx, room_id, resource_id, now).await?;
    let state_json = serde_json::to_string(envelope)
        .map_err(|_| MessageStoreError::CorruptData("failed to serialize rebrief resource"))?;
    sqlx::query(
        "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
         VALUES (?, ?, 1, ?, ?)",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .bind(state_json)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn load_room_resources_by_kind<T: DeserializeOwned>(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    expected_kind: &str,
    corrupt_msg: &'static str,
) -> Result<Vec<StoredRoomResourceEnvelope<T>>, MessageStoreError> {
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT state_json FROM resource_states WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_all(conn)
            .await?;
    let mut items = Vec::new();
    for raw in rows {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if value.get("kind").and_then(serde_json::Value::as_str) != Some(expected_kind) {
            continue;
        }
        let envelope: StoredRoomResourceEnvelope<T> = serde_json::from_value(value)
            .map_err(|_| MessageStoreError::CorruptData(corrupt_msg))?;
        items.push(envelope);
    }
    Ok(items)
}

fn sort_briefing_envelopes(items: &mut [StoredRoomResourceEnvelope<BriefingVersionRecord>]) {
    items.sort_by(|a, b| {
        a.record
            .version
            .cmp(&b.record.version)
            .then_with(|| a.record.artifact_id.cmp(&b.record.artifact_id))
    });
}

fn sort_comparison_envelopes(
    items: &mut [StoredRoomResourceEnvelope<RebriefComparisonSummaryRecord>],
) {
    items.sort_by(|a, b| {
        a.record
            .previous_version
            .cmp(&b.record.previous_version)
            .then_with(|| a.record.current_version.cmp(&b.record.current_version))
            .then_with(|| a.record.comparison_id.cmp(&b.record.comparison_id))
    });
}

fn validate_rebrief_comparison_summary_record(
    room_id: &RoomId,
    summary: &RebriefComparisonSummaryRecord,
) -> Result<(), MessageStoreError> {
    if summary.room_id != room_id.as_str() {
        return Err(validation_error(
            "room_id",
            "room_mismatch",
            "Re-brief comparison summary room_id must match the target room.",
        ));
    }
    for (field, value) in [
        ("comparison_id", summary.comparison_id.as_str()),
        (
            "previous_briefing_artifact_id",
            summary.previous_briefing_artifact_id.as_str(),
        ),
        (
            "current_briefing_artifact_id",
            summary.current_briefing_artifact_id.as_str(),
        ),
        ("mandate_artifact_id", summary.mandate_artifact_id.as_str()),
    ] {
        if !is_contract_identifier(value) {
            return Err(validation_error(
                field,
                "invalid_identifier",
                "Identifier must match the contract identifier pattern.",
            ));
        }
    }
    if summary.previous_briefing_artifact_id == summary.current_briefing_artifact_id {
        return Err(validation_error(
            "current_briefing_artifact_id",
            "duplicate_artifact",
            "Current briefing artifact identifier must differ from the previous briefing.",
        ));
    }
    if summary.previous_version < 1
        || summary.current_version < 2
        || summary.current_version <= summary.previous_version
    {
        return Err(validation_error(
            "current_version",
            "invalid_version_order",
            "Re-brief comparison requires previous_version >= 1 and current_version >= 2 > previous_version.",
        ));
    }
    if summary.rows.is_empty() || summary.rows.len() > 12 {
        return Err(validation_error(
            "rows",
            "invalid_length",
            "Re-brief comparison must contain between 1 and 12 delta rows.",
        ));
    }
    parse_utc_epoch_secs(&summary.created_at)?;
    let mut seen_keys = BTreeSet::new();
    for row in &summary.rows {
        if !seen_keys.insert(row.field_key.as_str()) {
            return Err(validation_error(
                "rows.field_key",
                "duplicate_field_key",
                "Re-brief comparison rows must not contain duplicate field_key entries.",
            ));
        }
        let label_len = row.field_label.chars().count();
        if label_len == 0 || label_len > MAX_REBRIEF_DELTA_LABEL_CHARS {
            return Err(validation_error(
                "rows.field_label",
                "invalid_length",
                "Delta row label must be between 1 and 64 characters.",
            ));
        }
        if row.previous_value.chars().count() > MAX_REBRIEF_DELTA_VALUE_CHARS
            || row.current_value.chars().count() > MAX_REBRIEF_DELTA_VALUE_CHARS
        {
            return Err(validation_error(
                "rows.value",
                "invalid_length",
                "Delta row values must be at most 400 characters.",
            ));
        }
        if !row.changed && row.previous_value != row.current_value {
            return Err(validation_error(
                "rows.changed",
                "inconsistent_change_flag",
                "Delta row with differing previous_value and current_value must mark changed as true.",
            ));
        }
        if !row.changed && row.delta_badge.is_some() {
            return Err(validation_error(
                "rows.delta_badge",
                "badge_requires_change",
                "Unchanged delta rows must not carry a delta_badge.",
            ));
        }
        if let Some(badge) = row.delta_badge.as_deref() {
            if badge.chars().count() > MAX_REBRIEF_DELTA_BADGE_CHARS {
                return Err(validation_error(
                    "rows.delta_badge",
                    "invalid_length",
                    "Delta row badge must be at most 32 characters.",
                ));
            }
        }
    }
    Ok(())
}

fn build_store_delta_row(
    field_key: RebriefDeltaFieldKey,
    previous_raw: &str,
    current_raw: &str,
    changed_badge: String,
) -> RebriefDeltaRowRecord {
    let prev_trimmed = previous_raw.trim();
    let curr_trimmed = current_raw.trim();
    let changed = prev_trimmed != curr_trimmed;
    let previous_value = bound_delta_chars(prev_trimmed, MAX_REBRIEF_DELTA_VALUE_CHARS);
    let current_value = bound_delta_chars(curr_trimmed, MAX_REBRIEF_DELTA_VALUE_CHARS);
    let delta_badge = if changed {
        Some(bound_delta_chars(
            changed_badge.trim(),
            MAX_REBRIEF_DELTA_BADGE_CHARS,
        ))
    } else {
        None
    };
    RebriefDeltaRowRecord {
        field_key,
        field_label: field_key.label().to_owned(),
        previous_value,
        current_value,
        changed,
        delta_badge,
    }
}

fn store_mandate_delta_badge(prev_band: Option<&str>, curr_band: Option<&str>) -> String {
    let cap_rank = |band: &str| match band {
        "conservative" => Some(10_u8),
        "balanced" => Some(15_u8),
        "active" => Some(22_u8),
        _ => None,
    };
    match (prev_band.and_then(cap_rank), curr_band.and_then(cap_rank)) {
        (Some(prev_cap), Some(curr_cap)) if curr_cap < prev_cap => "tighter cap".to_owned(),
        (Some(prev_cap), Some(curr_cap)) if curr_cap > prev_cap => "wider cap".to_owned(),
        _ => "mandate updated".to_owned(),
    }
}

fn store_cap_breach_delta_badge(prev: Option<i64>, curr: Option<i64>) -> String {
    match (prev, curr) {
        (Some(p), Some(c)) if c != p => {
            let delta = c.saturating_sub(p);
            let abs = delta.unsigned_abs();
            let whole = abs / 10;
            let tenths = abs % 10;
            if delta >= 0 {
                format!("+{whole}.{tenths} pts")
            } else {
                format!("{MINUS_SIGN}{whole}.{tenths} pts")
            }
        }
        _ => "cap status shifted".to_owned(),
    }
}

fn bound_delta_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut truncated: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn derive_rebrief_comparison_id(
    room_id: &str,
    previous_briefing_artifact_id: &str,
    current_briefing_artifact_id: &str,
    mandate_artifact_id: &str,
    previous_version: u64,
    current_version: u64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:rebrief_comparison:v1\0");
    hasher.update(room_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(previous_briefing_artifact_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(current_briefing_artifact_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(mandate_artifact_id.as_bytes());
    let digest = hasher.finalize();
    format!(
        "cmp_v{previous_version}_v{current_version}_{}",
        encode_hex(&digest[..8])
    )
}

// ============================================================================
// Internal types & addressing resolution helpers
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredDispatchMetadata {
    #[serde(default)]
    evidence_ids: Vec<String>,
    #[serde(default)]
    linked_contribution_ids: Vec<String>,
    #[serde(default)]
    latency_ms: Option<u64>,
    #[serde(default)]
    latency_display: Option<String>,
    #[serde(default)]
    dissent: bool,
    #[serde(default)]
    query: Option<String>,
}

#[derive(sqlx::FromRow)]
struct RoomStateRow {
    room_kind: String,
    room_status: String,
    reply_policy_mode: String,
    coordinator_principal_id: Option<String>,
    allow_broadcast: i64,
    allow_handoffs: i64,
    max_active_turns_per_bot: i64,
    max_bot_replies_per_message: i64,
    max_handoff_hops: i64,
    max_runs_per_turn: i64,
    max_tool_calls_per_turn: i64,
    token_budget: i64,
    run_timeout_seconds: i64,
    policy_revision: i64,
    roster_revision: i64,
    expires_at: Option<String>,
    last_event_sequence: i64,
}

struct LoadedRoomState {
    room_kind: RoomKind,
    room_status: RoomStatus,
    reply_policy_mode: RoomReplyPolicyMode,
    coordinator_principal_id: Option<PrincipalId>,
    allow_broadcast: bool,
    allow_handoffs: bool,
    execution_limits: RoomExecutionLimits,
    policy_revision: u64,
    roster_revision: u64,
    expires_at: Option<String>,
    last_event_sequence: u64,
}

#[derive(sqlx::FromRow)]
struct RosterMemberRow {
    bot_paused: bool,
    principal_id: String,
    kind: String,
    display_name: String,
    handle: Option<String>,
    room_role: String,
    status: String,
    in_room_members: i64,
    history_visible_from_seq: i64,
    operator_name: Option<String>,
    processing_destination: Option<String>,
    requested_capabilities_json: Option<String>,
    effective_permissions_json: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ParentMessageRow {
    contribution_id: String,
    room_seq: i64,
    root_contribution_id: Option<String>,
    parent_contribution_id: Option<String>,
    author_principal_id: String,
    author_kind: String,
    author_display_name: String,
    summary: String,
    body: String,
}

#[derive(sqlx::FromRow)]
struct MessageFullRow {
    contribution_id: String,
    room_id: String,
    message_order: i64,
    revision: i64,
    author_principal_id: String,
    author_kind: String,
    author_display_name: String,
    author_handle: Option<String>,
    contribution_kind: String,
    title: String,
    body: String,
    summary: String,
    status: String,
    stance: Option<String>,
    root_contribution_id: Option<String>,
    parent_contribution_id: Option<String>,
    audience_json: String,
    addressed_principal_ids_json: String,
    turn_id: Option<String>,
    bot_run_id: Option<String>,
    handoff_id: Option<String>,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct HandoffRow {
    handoff_id: String,
    turn_id: String,
    room_id: String,
    requester_principal_id: String,
    target_principal_id: String,
    task: String,
    parent_run_id: String,
    originating_message_id: String,
    child_run_id: Option<String>,
    result_contribution_id: Option<String>,
    hop_depth: i64,
    status: String,
    rejection_reason: Option<String>,
    created_at: String,
}

#[allow(clippy::too_many_arguments)]
fn resolve_preview_read_only(
    room_id: &RoomId,
    state: &LoadedRoomState,
    policy: &RoomPolicy,
    roster: &[RoomMember],
    now_epoch: u64,
    sender_principal_id: &PrincipalId,
    body: &str,
    addressing: &AddressingSelection,
    active_display_filter_principal_ids: &[PrincipalId],
    parent_summary: Option<ParentMessageSummaryRecord>,
) -> Result<RoomMessagePreviewRecord, MessageStoreError> {
    // Active display filter is strictly ignored for audience & responder resolution.
    let _ignored_filter = active_display_filter_principal_ids;

    let mut active_by_id: BTreeMap<PrincipalId, &RoomMember> = BTreeMap::new();
    for member in roster {
        if member.is_active() {
            active_by_id.insert(member.principal_id().clone(), member);
        }
    }

    // Humans-only short-circuit: never inspect bot mentions or broadcast limits;
    // delegate directly to the pure domain engine for human-only audience.
    if addressing.humans_only {
        let domain_req = AddressingPreviewRequest {
            room_id: room_id.clone(),
            sender_principal_id: sender_principal_id.clone(),
            body: body.to_owned(),
            addressing: addressing.clone(),
            expected_roster_revision: None,
            expected_policy_revision: None,
            active_display_filter_principal_ids: active_display_filter_principal_ids.to_vec(),
        };
        let domain_preview = resolve_addressing_preview(policy, roster, now_epoch, &domain_req)
            .map_err(map_addressing_error)?;
        return Ok(RoomMessagePreviewRecord {
            room_id: room_id.as_str().to_owned(),
            roster_revision: state.roster_revision,
            policy_revision: state.policy_revision,
            addressing_mode: domain_preview.addressing_mode.as_str().to_owned(),
            audience: domain_preview
                .audience
                .into_iter()
                .map(domain_recipient_to_record)
                .collect(),
            responders: Vec::new(),
            ambiguous_mentions: Vec::new(),
            unknown_mentions: Vec::new(),
            convened_via_desk: false,
            humans_only: true,
            broadcast_bound_exceeded: false,
            display_filter_ignored: true,
            estimated_bot_runs: 0,
            parent_summary,
        });
    }

    // Validate selected recipients against active roster.
    let mut explicit_selected: BTreeSet<PrincipalId> = BTreeSet::new();
    for pid in &addressing.selected_principal_ids {
        if !active_by_id.contains_key(pid) {
            return Err(validation_error(
                "addressing.selected_principal_ids",
                "invalid_recipient",
                "Selected recipient is not an active room member.",
            ));
        }
        explicit_selected.insert(pid.clone());
    }

    // Collect deduplicated mentions from explicit handles + message body.
    let mut combined_mentions = Vec::new();
    let mut seen_mentions = BTreeSet::new();
    for handle in &addressing.mention_handles {
        let tok = handle.trim().strip_prefix('@').unwrap_or(handle.trim());
        if !tok.is_empty() && seen_mentions.insert(tok.to_ascii_lowercase()) {
            combined_mentions.push(tok.to_owned());
        }
    }
    for tok in extract_body_mentions(body) {
        if seen_mentions.insert(tok.to_ascii_lowercase()) {
            combined_mentions.push(tok);
        }
    }

    let mut explicit_desk_requested = addressing.desk_convened;
    let mut resolved_mention_ids: BTreeSet<PrincipalId> = BTreeSet::new();
    let mut ambiguous_mentions: Vec<String> = Vec::new();
    let mut unknown_mentions: Vec<String> = Vec::new();
    for mention in &combined_mentions {
        if mention.eq_ignore_ascii_case(DESK_MENTION_HANDLE) {
            explicit_desk_requested = true;
            continue;
        }
        let mut matches: Vec<PrincipalId> = active_by_id
            .values()
            .filter(|m| m.handle().eq_ignore_ascii_case(mention))
            .map(|m| m.principal_id().clone())
            .collect();
        if matches.is_empty() {
            matches = active_by_id
                .values()
                .filter(|m| m.display_name().eq_ignore_ascii_case(mention))
                .map(|m| m.principal_id().clone())
                .collect();
        }
        match matches.len() {
            0 => {
                unknown_mentions.push(format!("@{mention}"));
            }
            1 => {
                resolved_mention_ids.insert(matches[0].clone());
            }
            _ => {
                ambiguous_mentions.push(format!("@{mention}"));
            }
        }
    }
    ambiguous_mentions.sort();

    let max_direct = policy
        .execution_limits()
        .max_bot_replies_per_message()
        .min(policy.execution_limits().max_runs_per_turn());

    // Fast path: when there are no ambiguous mentions and broadcast does not
    // exceed bounds, delegate directly to the pure domain engine so preview and
    // send share identical authoritative semantics.
    if ambiguous_mentions.is_empty() {
        let mut preview_addressing = addressing.clone();
        if preview_addressing.mode == AddressingMode::Broadcast {
            // Preview inspects broadcast recipients BEFORE owner confirmation.
            preview_addressing.broadcast_confirmed = true;
        }
        let domain_req = AddressingPreviewRequest {
            room_id: room_id.clone(),
            sender_principal_id: sender_principal_id.clone(),
            body: body.to_owned(),
            addressing: preview_addressing,
            expected_roster_revision: None,
            expected_policy_revision: None,
            active_display_filter_principal_ids: active_display_filter_principal_ids.to_vec(),
        };
        match resolve_addressing_preview(policy, roster, now_epoch, &domain_req) {
            Ok(domain_preview) => {
                let count = u32::try_from(domain_preview.responders.len()).unwrap_or(u32::MAX);
                if addressing.mode == AddressingMode::Broadcast && count > max_direct {
                    return Ok(build_broadcast_bound_exceeded_preview(
                        room_id,
                        state,
                        &active_by_id,
                        domain_preview.unknown_mentions,
                        parent_summary,
                    ));
                }
                if count > max_direct {
                    return Err(MessageStoreError::Conflict {
                        code: RoomConflictCode::BudgetExceeded,
                    });
                }
                return Ok(RoomMessagePreviewRecord {
                    room_id: room_id.as_str().to_owned(),
                    roster_revision: state.roster_revision,
                    policy_revision: state.policy_revision,
                    addressing_mode: domain_preview.addressing_mode.as_str().to_owned(),
                    audience: domain_preview
                        .audience
                        .into_iter()
                        .map(domain_recipient_to_record)
                        .collect(),
                    responders: domain_preview
                        .responders
                        .into_iter()
                        .map(domain_recipient_to_record)
                        .collect(),
                    ambiguous_mentions: Vec::new(),
                    unknown_mentions: domain_preview.unknown_mentions,
                    convened_via_desk: domain_preview.convened_via_desk,
                    humans_only: domain_preview.humans_only,
                    broadcast_bound_exceeded: false,
                    display_filter_ignored: true,
                    estimated_bot_runs: domain_preview.estimated_bot_runs,
                    parent_summary,
                });
            }
            Err(AddressingError::BroadcastBoundExceeded { .. }) => {
                return Ok(build_broadcast_bound_exceeded_preview(
                    room_id,
                    state,
                    &active_by_id,
                    unknown_mentions,
                    parent_summary,
                ));
            }
            Err(other) => return Err(map_addressing_error(other)),
        }
    }

    // Ambiguous mention preview path: surface all ambiguous handles without
    // broadening responders or silently falling back to coordinator.
    let mut broadcast_bound_exceeded = false;
    let mut convened_via_desk = false;
    let mut responder_reasons: BTreeMap<PrincipalId, RecipientReason> = BTreeMap::new();
    match addressing.mode {
        AddressingMode::Broadcast => {
            if !policy.reply_policy().allow_broadcast() {
                return Err(map_addressing_error(AddressingError::BroadcastNotAllowed));
            }
            let eligible_bots: Vec<PrincipalId> = active_by_id
                .values()
                .filter(|m| m.is_eligible_bot_responder())
                .map(|m| m.principal_id().clone())
                .collect();
            let eligible_count = u32::try_from(eligible_bots.len()).unwrap_or(u32::MAX);
            if eligible_count > max_direct {
                broadcast_bound_exceeded = true;
            } else {
                for id in eligible_bots {
                    responder_reasons.insert(id, RecipientReason::Broadcast);
                }
            }
        }
        AddressingMode::ExplicitSelection | AddressingMode::DefaultPolicy => {
            for id in &explicit_selected {
                if active_by_id[id].is_eligible_bot_responder() {
                    responder_reasons.insert(id.clone(), RecipientReason::Selected);
                }
            }
            for id in &resolved_mention_ids {
                if active_by_id[id].is_eligible_bot_responder() {
                    responder_reasons
                        .entry(id.clone())
                        .or_insert(RecipientReason::Mention);
                }
            }
            let requested = u32::try_from(responder_reasons.len()).unwrap_or(u32::MAX);
            if requested > max_direct {
                return Err(MessageStoreError::Conflict {
                    code: RoomConflictCode::BudgetExceeded,
                });
            }
            if explicit_desk_requested {
                if let Some(coordinator_id) = policy.reply_policy().coordinator_principal_id() {
                    if u32::try_from(responder_reasons.len()).unwrap_or(u32::MAX) < max_direct {
                        if let Some(coordinator) = active_by_id.get(coordinator_id) {
                            if coordinator.is_eligible_bot_responder() {
                                responder_reasons
                                    .entry(coordinator_id.clone())
                                    .or_insert(RecipientReason::Mention);
                            }
                        }
                    }
                }
                for (id, member) in &active_by_id {
                    if u32::try_from(responder_reasons.len()).unwrap_or(u32::MAX) >= max_direct {
                        break;
                    }
                    if member.is_eligible_bot_responder() {
                        responder_reasons
                            .entry(id.clone())
                            .or_insert(RecipientReason::Mention);
                    }
                }
                convened_via_desk = !responder_reasons.is_empty();
            }
        }
    }

    let mut audience = Vec::with_capacity(active_by_id.len());
    let mut responders = Vec::with_capacity(responder_reasons.len());
    for (id, member) in &active_by_id {
        let reason = if let Some(&r) = responder_reasons.get(id) {
            r
        } else if explicit_selected.contains(id) {
            RecipientReason::Selected
        } else if resolved_mention_ids.contains(id) {
            RecipientReason::Mention
        } else {
            RecipientReason::RoomMember
        };
        let eligible = member.is_eligible_bot_responder();
        let excluded_reason = if broadcast_bound_exceeded && eligible {
            Some("broadcast exceeds room max_bot_replies_per_message limit".to_owned())
        } else {
            excluded_reason_for_member(member)
        };
        let rec = ResolvedRecipientRecord {
            principal_id: id.as_str().to_owned(),
            kind: principal_kind_str(member.kind()).to_owned(),
            display_name: member.display_name().to_owned(),
            handle: Some(format!("@{}", member.handle())),
            room_role: member.role().as_str().to_owned(),
            reason: reason.as_str().to_owned(),
            eligible_to_respond: eligible,
            excluded_reason,
        };
        if responder_reasons.contains_key(id) {
            responders.push(rec.clone());
        }
        audience.push(rec);
    }

    let estimated_bot_runs = u32::try_from(responders.len()).unwrap_or(u32::MAX);
    Ok(RoomMessagePreviewRecord {
        room_id: room_id.as_str().to_owned(),
        roster_revision: state.roster_revision,
        policy_revision: state.policy_revision,
        addressing_mode: addressing.mode.as_str().to_owned(),
        audience,
        responders,
        ambiguous_mentions,
        unknown_mentions,
        convened_via_desk,
        humans_only: false,
        broadcast_bound_exceeded,
        display_filter_ignored: true,
        estimated_bot_runs,
        parent_summary,
    })
}

fn build_broadcast_bound_exceeded_preview(
    room_id: &RoomId,
    state: &LoadedRoomState,
    active_by_id: &BTreeMap<PrincipalId, &RoomMember>,
    unknown_mentions: Vec<String>,
    parent_summary: Option<ParentMessageSummaryRecord>,
) -> RoomMessagePreviewRecord {
    let audience = active_by_id
        .iter()
        .map(|(id, member)| {
            let eligible = member.is_eligible_bot_responder();
            let excluded_reason = if eligible {
                Some("broadcast exceeds room max_bot_replies_per_message limit".to_owned())
            } else {
                excluded_reason_for_member(member)
            };
            ResolvedRecipientRecord {
                principal_id: id.as_str().to_owned(),
                kind: principal_kind_str(member.kind()).to_owned(),
                display_name: member.display_name().to_owned(),
                handle: Some(format!("@{}", member.handle())),
                room_role: member.role().as_str().to_owned(),
                reason: RecipientReason::RoomMember.as_str().to_owned(),
                eligible_to_respond: eligible,
                excluded_reason,
            }
        })
        .collect();

    RoomMessagePreviewRecord {
        room_id: room_id.as_str().to_owned(),
        roster_revision: state.roster_revision,
        policy_revision: state.policy_revision,
        addressing_mode: AddressingMode::Broadcast.as_str().to_owned(),
        audience,
        responders: Vec::new(),
        ambiguous_mentions: Vec::new(),
        unknown_mentions,
        convened_via_desk: false,
        humans_only: false,
        broadcast_bound_exceeded: true,
        display_filter_ignored: true,
        estimated_bot_runs: 0,
        parent_summary,
    }
}

fn excluded_reason_for_member(member: &RoomMember) -> Option<String> {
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

fn domain_recipient_to_record(
    recipient: terminalq_domain::addressing::ResolvedRecipient,
) -> ResolvedRecipientRecord {
    ResolvedRecipientRecord {
        principal_id: recipient.principal_id.as_str().to_owned(),
        kind: principal_kind_str(recipient.kind).to_owned(),
        display_name: recipient.display_name,
        handle: Some(format!("@{}", recipient.handle)),
        room_role: recipient.role.as_str().to_owned(),
        reason: recipient.reason.as_str().to_owned(),
        eligible_to_respond: recipient.eligible_to_respond,
        excluded_reason: recipient.excluded_reason,
    }
}

const fn principal_kind_str(kind: PrincipalKind) -> &'static str {
    match kind {
        PrincipalKind::Human => "human",
        PrincipalKind::Bot => "bot",
    }
}

fn map_addressing_error(error: AddressingError) -> MessageStoreError {
    match error {
        AddressingError::InvalidContributionId => validation_error(
            "parent_contribution_id",
            "invalid_identifier",
            "Parent contribution identifier is invalid.",
        ),
        AddressingError::BlankMessageBody => {
            validation_error("body", "invalid_length", "Message body must not be blank.")
        }
        AddressingError::StaleRosterRevision { .. }
        | AddressingError::AmbiguousMention { .. }
        | AddressingError::CoordinatorUnavailable { .. } => MessageStoreError::Conflict {
            code: RoomConflictCode::StaleRosterRevision,
        },
        AddressingError::StalePolicyRevision { .. } => MessageStoreError::Conflict {
            code: RoomConflictCode::StalePolicyRevision,
        },
        AddressingError::RoomNotActive { status } => match status {
            RoomStatus::Archived => MessageStoreError::Conflict {
                code: RoomConflictCode::RoomReadOnly,
            },
            RoomStatus::Expired => MessageStoreError::Conflict {
                code: RoomConflictCode::RoomExpired,
            },
            RoomStatus::Active => MessageStoreError::CorruptData("unexpected active status error"),
        },
        AddressingError::SenderNotInRoster { .. } | AddressingError::SenderUnauthorized(_) => {
            MessageStoreError::Forbidden
        }
        AddressingError::DuplicateRosterPrincipal { .. } => {
            MessageStoreError::CorruptData("duplicate principal in room roster")
        }
        AddressingError::UnknownOrInactiveRecipient { .. } => validation_error(
            "addressing.selected_principal_ids",
            "invalid_recipient",
            "Selected recipient is not an active room member.",
        ),
        AddressingError::UnresolvedMention { .. } => validation_error(
            "addressing.mention_handles",
            "unresolved_mention",
            "Mentioned handle does not match any active room member.",
        ),
        AddressingError::EmptyExplicitSelection => validation_error(
            "addressing",
            "empty_selection",
            "Explicit selection requires at least one selected recipient or mention.",
        ),
        AddressingError::BroadcastNotAllowed => validation_error(
            "addressing.mode",
            "broadcast_disabled",
            "Broadcast addressing is disabled by room policy.",
        ),
        AddressingError::BroadcastConfirmationRequired => validation_error(
            "addressing.broadcast_confirmed",
            "confirmation_required",
            "Broadcast addressing requires explicit confirmation.",
        ),
        AddressingError::BroadcastBoundExceeded { .. }
        | AddressingError::ResponderLimitExceeded { .. } => MessageStoreError::Conflict {
            code: RoomConflictCode::BudgetExceeded,
        },
        AddressingError::CrossRoomParent { .. } => MessageStoreError::NotFound,
        AddressingError::SelfParent { .. } => validation_error(
            "parent_contribution_id",
            "invalid_parent",
            "A message cannot reply to itself.",
        ),
    }
}

fn authorize_sender_for_write(
    roster: &[RoomMember],
    actor_principal_id: &PrincipalId,
    effective_status: RoomStatus,
    action: RoomAction,
) -> Result<(), MessageStoreError> {
    let sender = roster
        .iter()
        .find(|m| m.principal_id() == actor_principal_id)
        .ok_or(MessageStoreError::Forbidden)?;
    if !sender.is_active() {
        return Err(MessageStoreError::Forbidden);
    }
    // Check room lifecycle state before role checks for active members?
    // Wait: viewers must get 403 Forbidden even on active rooms, while active
    // non-viewers get 409 room_read_only / room_expired on archived/expired rooms.
    // `RoomMember::authorize` checks room status first for Expired/Archived and
    // role checks on Active — check role first for viewers attempting writes so
    // viewer writes always reject cleanly with 403, while archived/expired
    // rejections still return 409 for writers and 403 for outsiders.
    if sender.role() == RoomMembershipRole::Viewer {
        return Err(MessageStoreError::Forbidden);
    }
    if action == RoomAction::InitiateTurn && sender.kind() != PrincipalKind::Human {
        return Err(MessageStoreError::Forbidden);
    }
    sender
        .authorize(action, effective_status)
        .map_err(|err| match err {
            terminalq_domain::membership::MembershipError::RoomExpired => {
                MessageStoreError::Conflict {
                    code: RoomConflictCode::RoomExpired,
                }
            }
            terminalq_domain::membership::MembershipError::RoomReadOnly => {
                MessageStoreError::Conflict {
                    code: RoomConflictCode::RoomReadOnly,
                }
            }
            _ => MessageStoreError::Forbidden,
        })
}

fn build_domain_room_policy(state: &LoadedRoomState) -> Result<RoomPolicy, MessageStoreError> {
    let reply_policy = RoomReplyPolicy::new(
        state.reply_policy_mode,
        state.coordinator_principal_id.clone(),
        state.allow_broadcast,
        state.allow_handoffs,
    )
    .map_err(|_| MessageStoreError::CorruptData("invalid stored room reply policy"))?;

    let policy = RoomPolicy::new_persistent()
        .update_reply_policy(Revision::zero(), reply_policy, 0)
        .map_err(|_| MessageStoreError::CorruptData("failed to initialize reply policy"))?
        .update_execution_limits(
            Revision::new(1).expect("valid revision"),
            state.execution_limits,
            0,
        )
        .map_err(|_| MessageStoreError::CorruptData("failed to initialize execution limits"))?;
    Ok(policy)
}

// ============================================================================
// SQL loading, projection & persistence helpers
// ============================================================================

async fn load_room_state_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<LoadedRoomState, MessageStoreError> {
    let row: Option<RoomStateRow> = sqlx::query_as(
        "SELECT rs.room_kind, rs.room_status, rs.reply_policy_mode, \
                rs.coordinator_principal_id, rs.allow_broadcast, rs.allow_handoffs, \
                rs.max_active_turns_per_bot, rs.max_bot_replies_per_message, \
                rs.max_handoff_hops, rs.max_runs_per_turn, rs.max_tool_calls_per_turn, \
                rs.token_budget, rs.run_timeout_seconds, \
                rs.policy_revision, rs.roster_revision, rs.expires_at, \
                COALESCE(h.last_event_sequence, 0) AS last_event_sequence \
         FROM rooms r \
         JOIN room_settings rs ON rs.room_id = r.id \
         LEFT JOIN room_mutation_heads h ON h.room_id = r.id \
         WHERE r.id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(conn)
    .await?;

    let Some(row) = row else {
        return Err(MessageStoreError::RoomNotFound);
    };

    let room_kind = match row.room_kind.as_str() {
        "persistent" => RoomKind::Persistent,
        "temporary" => RoomKind::Temporary,
        _ => return Err(MessageStoreError::CorruptData("invalid room_kind")),
    };
    let room_status = match row.room_status.as_str() {
        "active" => RoomStatus::Active,
        "archived" => RoomStatus::Archived,
        "expired" => RoomStatus::Expired,
        _ => return Err(MessageStoreError::CorruptData("invalid room_status")),
    };
    let reply_policy_mode = match row.reply_policy_mode.as_str() {
        "explicit_only" => RoomReplyPolicyMode::ExplicitOnly,
        "coordinator_opt_in" => RoomReplyPolicyMode::CoordinatorOptIn,
        _ => return Err(MessageStoreError::CorruptData("invalid reply_policy_mode")),
    };
    let coordinator_principal_id = row
        .coordinator_principal_id
        .map(PrincipalId::parse)
        .transpose()
        .map_err(|_| MessageStoreError::CorruptData("invalid coordinator_principal_id"))?;

    let execution_limits = RoomExecutionLimits::new(
        u32::try_from(row.max_active_turns_per_bot)
            .map_err(|_| MessageStoreError::CorruptData("invalid max_active_turns_per_bot"))?,
        u32::try_from(row.max_bot_replies_per_message)
            .map_err(|_| MessageStoreError::CorruptData("invalid max_bot_replies_per_message"))?,
        u32::try_from(row.max_handoff_hops)
            .map_err(|_| MessageStoreError::CorruptData("invalid max_handoff_hops"))?,
        u32::try_from(row.max_runs_per_turn)
            .map_err(|_| MessageStoreError::CorruptData("invalid max_runs_per_turn"))?,
        u32::try_from(row.max_tool_calls_per_turn)
            .map_err(|_| MessageStoreError::CorruptData("invalid max_tool_calls_per_turn"))?,
        non_neg_u64(row.token_budget, "negative token_budget")?,
        non_neg_u64(row.run_timeout_seconds, "negative run_timeout_seconds")?,
    )
    .map_err(|_| MessageStoreError::CorruptData("stored execution limits out of bounds"))?;

    Ok(LoadedRoomState {
        room_kind,
        room_status,
        reply_policy_mode,
        coordinator_principal_id,
        allow_broadcast: row.allow_broadcast != 0,
        allow_handoffs: row.allow_handoffs != 0,
        execution_limits,
        policy_revision: non_neg_u64(row.policy_revision, "negative policy_revision")?,
        roster_revision: non_neg_u64(row.roster_revision, "negative roster_revision")?,
        expires_at: row.expires_at,
        last_event_sequence: non_neg_u64(row.last_event_sequence, "negative last_event_sequence")?,
    })
}

fn effective_room_status(
    state: &LoadedRoomState,
    now_epoch: u64,
) -> Result<RoomStatus, MessageStoreError> {
    if state.room_status == RoomStatus::Expired {
        return Ok(RoomStatus::Expired);
    }
    if state.room_kind == RoomKind::Temporary {
        if let Some(expires_at) = state.expires_at.as_deref() {
            let expires_epoch = parse_utc_epoch_secs(expires_at)?;
            if now_epoch >= expires_epoch {
                return Ok(RoomStatus::Expired);
            }
        }
    }
    Ok(state.room_status)
}

async fn load_domain_roster_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<Vec<RoomMember>, MessageStoreError> {
    let rows: Vec<RosterMemberRow> = sqlx::query_as(
        "SELECT p.id AS principal_id, \
                p.kind AS kind, \
                p.display_name AS display_name, \
                rmd.handle AS handle, \
                rmd.room_role AS room_role, \
                rmd.status AS status, \
                COALESCE(rmd.availability_status = 'paused', 0) AS bot_paused, \
                CASE WHEN rm.principal_id IS NOT NULL THEN 1 ELSE 0 END AS in_room_members, \
                rmd.history_visible_from_seq AS history_visible_from_seq, \
                rmd.operator_name AS operator_name, \
                rmd.processing_destination AS processing_destination, \
                rmd.requested_capabilities_json AS requested_capabilities_json, \
                rmd.effective_permissions_json AS effective_permissions_json \
         FROM room_member_details rmd \
         JOIN principals p ON p.id = rmd.principal_id \
         LEFT JOIN room_members rm \
           ON rm.room_id = rmd.room_id AND rm.principal_id = rmd.principal_id \
         WHERE rmd.room_id = ? \
         ORDER BY p.id ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(conn)
    .await?;

    let mut members = Vec::with_capacity(rows.len());
    for row in rows {
        let principal_id = PrincipalId::parse(&row.principal_id)
            .map_err(|_| MessageStoreError::CorruptData("invalid member principal_id"))?;
        let kind = match row.kind.as_str() {
            "human" => PrincipalKind::Human,
            "bot" => PrincipalKind::Bot,
            _ => return Err(MessageStoreError::CorruptData("invalid principal kind")),
        };
        let role = match row.room_role.as_str() {
            "owner" => RoomMembershipRole::Owner,
            "member" => RoomMembershipRole::Member,
            "viewer" => RoomMembershipRole::Viewer,
            _ => return Err(MessageStoreError::CorruptData("invalid room_role")),
        };
        let status = match (row.status.as_str(), row.in_room_members != 0) {
            ("active", true) => RoomMemberStatus::Active,
            ("active", false) => RoomMemberStatus::Removed,
            ("invited", _) => RoomMemberStatus::Invited,
            ("removed", _) => RoomMemberStatus::Removed,
            _ => return Err(MessageStoreError::CorruptData("invalid member status")),
        };
        let visible_from_seq = non_neg_u64(
            row.history_visible_from_seq,
            "negative history_visible_from_seq",
        )?;
        let boundary = HistoryBoundary::explicit_range(
            visible_from_seq,
            None,
            format!("Visible from sequence {visible_from_seq}"),
        )
        .map_err(|_| MessageStoreError::CorruptData("invalid stored history boundary"))?;

        let bot_disclosure = if kind == PrincipalKind::Bot {
            let requested: Vec<String> = match row.requested_capabilities_json.as_deref() {
                Some(raw) => serde_json::from_str(raw).map_err(|_| {
                    MessageStoreError::CorruptData("invalid requested_capabilities_json")
                })?,
                None => DEFAULT_BOT_MEMBER_CAPABILITIES
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
            };
            let effective: Vec<String> = match row.effective_permissions_json.as_deref() {
                Some(raw) => serde_json::from_str(raw).map_err(|_| {
                    MessageStoreError::CorruptData("invalid effective_permissions_json")
                })?,
                None => Vec::new(),
            };
            Some(
                BotCapabilityDisclosure::new(
                    row.operator_name
                        .unwrap_or_else(|| DEFAULT_BOT_OPERATOR_NAME.to_owned()),
                    row.processing_destination
                        .unwrap_or_else(|| DEFAULT_BOT_PROCESSING_DESTINATION.to_owned()),
                    requested,
                    effective,
                    false,
                    false,
                )
                .map_err(|_| MessageStoreError::CorruptData("invalid stored bot disclosure"))?,
            )
        } else {
            None
        };

        let principal = Principal::new(principal_id.clone(), kind, row.display_name)
            .map_err(|_| MessageStoreError::CorruptData("invalid stored principal"))?;
        let raw_handle = row
            .handle
            .unwrap_or_else(|| crate::membership::derive_member_handle(principal_id.as_str()));
        let member = RoomMember::new(
            &principal,
            raw_handle,
            role,
            status,
            boundary,
            bot_disclosure,
        )
        .map_err(|_| MessageStoreError::CorruptData("invalid stored room member"))?;
        members.push(member.with_bot_paused(row.bot_paused));
    }

    Ok(members)
}

async fn load_parent_message_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    parent_id: &ContributionId,
) -> Result<Option<ParentMessageRow>, MessageStoreError> {
    let row: Option<ParentMessageRow> = sqlx::query_as(
        "SELECT m.contribution_id, m.room_seq, m.root_contribution_id, m.parent_contribution_id, \
                m.author_principal_id, p.kind AS author_kind, p.display_name AS author_display_name, \
                m.summary, m.body \
         FROM room_messages m \
         JOIN principals p ON p.id = m.author_principal_id \
         WHERE m.room_id = ? AND m.contribution_id = ?",
    )
    .bind(room_id.as_str())
    .bind(parent_id.as_str())
    .fetch_optional(conn)
    .await?;
    Ok(row)
}

fn parent_row_to_domain_ref(
    room_id: &RoomId,
    row: &ParentMessageRow,
) -> Result<ParentContributionRef, MessageStoreError> {
    let contribution_id = ContributionId::parse(&row.contribution_id)
        .map_err(|_| MessageStoreError::CorruptData("invalid parent contribution_id"))?;
    let root_contribution_id = match row.root_contribution_id.as_deref() {
        Some(root) => ContributionId::parse(root)
            .map_err(|_| MessageStoreError::CorruptData("invalid parent root_contribution_id"))?,
        None => contribution_id.clone(),
    };
    let parent_contribution_id = row
        .parent_contribution_id
        .as_deref()
        .map(ContributionId::parse)
        .transpose()
        .map_err(|_| MessageStoreError::CorruptData("invalid grandparent contribution_id"))?;
    Ok(ParentContributionRef {
        contribution_id,
        root_contribution_id,
        parent_contribution_id,
        room_id: room_id.clone(),
        room_seq: non_neg_u64(row.room_seq, "negative parent room_seq")?,
    })
}

fn project_parent_summary(
    parent: &ParentMessageRow,
    caller_boundary: &HistoryBoundary,
) -> Result<ParentMessageSummaryRecord, MessageStoreError> {
    let room_id = RoomId::parse("room_placeholder").expect("valid placeholder room");
    let parent_ref = parent_row_to_domain_ref(&room_id, parent)?;
    let raw_excerpt = if !parent.summary.trim().is_empty() {
        parent.summary.trim()
    } else {
        parent.body.trim()
    };
    let bounded_excerpt: String = raw_excerpt.chars().take(MAX_PARENT_EXCERPT_CHARS).collect();
    let domain_view = resolve_parent_preview(&parent_ref, caller_boundary, &bounded_excerpt);

    if domain_view.restricted_by_history_boundary {
        Ok(ParentMessageSummaryRecord {
            contribution_id: domain_view.contribution_id.as_str().to_owned(),
            root_contribution_id: domain_view.root_contribution_id.as_str().to_owned(),
            restricted_by_history_boundary: true,
            author: None,
            excerpt: None,
        })
    } else {
        Ok(ParentMessageSummaryRecord {
            contribution_id: domain_view.contribution_id.as_str().to_owned(),
            root_contribution_id: domain_view.root_contribution_id.as_str().to_owned(),
            restricted_by_history_boundary: false,
            author: Some(BoundedPrincipalSummary {
                principal_id: parent.author_principal_id.clone(),
                kind: parent.author_kind.clone(),
                display_name: parent.author_display_name.clone(),
            }),
            excerpt: domain_view.excerpt,
        })
    }
}

async fn project_contribution_row(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    caller_principal_id: &PrincipalId,
    caller_boundary: &HistoryBoundary,
    row: &MessageFullRow,
) -> Result<ContributionRecord, MessageStoreError> {
    let audience: Vec<PrincipalSummaryRecord> =
        serde_json::from_str(&row.audience_json).unwrap_or_default();
    let addressed_principal_ids: Vec<String> =
        serde_json::from_str(&row.addressed_principal_ids_json)
            .map_err(|_| MessageStoreError::CorruptData("invalid addressed_principal_ids_json"))?;

    let dispatch_meta: Option<StoredDispatchMetadata> = sqlx::query_scalar::<_, String>(
        "SELECT state_json FROM resource_states WHERE resource_id = ? AND room_id = ?",
    )
    .bind(&row.contribution_id)
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?
    .and_then(|raw| serde_json::from_str(&raw).ok());

    let (evidence_ids, raw_linked, latency_ms, latency_display, dissent, query) =
        match dispatch_meta {
            Some(meta) => (
                meta.evidence_ids,
                meta.linked_contribution_ids,
                meta.latency_ms,
                meta.latency_display,
                if row.contribution_kind == "message" {
                    None
                } else {
                    Some(meta.dissent)
                },
                meta.query,
            ),
            None => (
                Vec::new(),
                Vec::new(),
                None,
                None,
                if row.contribution_kind == "message" {
                    None
                } else {
                    Some(row.stance.as_deref() == Some("challenges"))
                },
                None,
            ),
        };

    // Never leak citations/linked references pointing outside the caller's history boundary.
    let mut visible_linked = Vec::new();
    for linked_id in raw_linked {
        let linked_seq: Option<i64> = sqlx::query_scalar(
            "SELECT room_seq FROM room_messages WHERE room_id = ? AND contribution_id = ?",
        )
        .bind(room_id.as_str())
        .bind(&linked_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(seq_i64) = linked_seq {
            let seq = non_neg_u64(seq_i64, "negative linked room_seq")?;
            if caller_boundary.permits_seq(seq) {
                visible_linked.push(linked_id);
            }
        }
    }
    let linked_contribution_ids = if visible_linked.is_empty() {
        None
    } else {
        Some(visible_linked)
    };

    let handoff = match row.handoff_id.as_deref() {
        Some(hid) => load_handoff_summary_tx(conn, room_id, hid).await?,
        None => None,
    };

    let pinned_by_me: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM room_pins \
             WHERE room_id = ? AND scope = 'personal' AND owner_principal_id = ? \
               AND target_kind = 'contribution' AND target_id = ? \
         )",
    )
    .bind(room_id.as_str())
    .bind(caller_principal_id.as_str())
    .bind(&row.contribution_id)
    .fetch_one(&mut *conn)
    .await?;

    let pinned_in_room: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM room_pins \
             WHERE room_id = ? AND scope = 'room' \
               AND target_kind = 'contribution' AND target_id = ? \
         )",
    )
    .bind(room_id.as_str())
    .bind(&row.contribution_id)
    .fetch_one(&mut *conn)
    .await?;

    let author_handle = row.author_handle.clone().or_else(|| {
        Some(format!(
            "@{}",
            crate::membership::derive_member_handle(&row.author_principal_id)
        ))
    });

    let in_collapsed_thread = match row.turn_id.as_deref() {
        Some(tid) => {
            let convened = load_turn_convened_via_desk_tx(conn, room_id, tid).await?;
            let is_collapsed_turn = if convened {
                true
            } else {
                let planned_json: Option<String> = sqlx::query_scalar(
                    "SELECT planned_bot_principal_ids_json FROM room_turns WHERE room_id = ? AND turn_id = ?",
                )
                .bind(room_id.as_str())
                .bind(tid)
                .fetch_optional(&mut *conn)
                .await?;
                let multi_planned = planned_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
                    .is_some_and(|ids| ids.len() > 1);
                if multi_planned {
                    true
                } else {
                    let run_count: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM room_bot_runs WHERE room_id = ? AND turn_id = ?",
                    )
                    .bind(room_id.as_str())
                    .bind(tid)
                    .fetch_one(&mut *conn)
                    .await?;
                    if run_count > 1 {
                        true
                    } else {
                        let handoff_exists: bool = sqlx::query_scalar(
                            "SELECT EXISTS(SELECT 1 FROM room_handoffs WHERE room_id = ? AND turn_id = ?)",
                        )
                        .bind(room_id.as_str())
                        .bind(tid)
                        .fetch_one(&mut *conn)
                        .await?;
                        handoff_exists
                    }
                }
            };
            if is_collapsed_turn {
                Some(row.contribution_kind == "dispatch")
            } else {
                Some(false)
            }
        }
        None => None,
    };

    let humans_only = is_humans_only_audience(&row.contribution_kind, &audience);

    Ok(ContributionRecord {
        contribution_id: row.contribution_id.clone(),
        room_id: row.room_id.clone(),
        order: non_neg_u64(row.message_order, "negative message_order")?,
        author: PrincipalSummaryRecord {
            principal_id: row.author_principal_id.clone(),
            kind: row.author_kind.clone(),
            display_name: row.author_display_name.clone(),
            handle: author_handle,
        },
        kind: row.contribution_kind.clone(),
        title: row.title.clone(),
        summary: row.summary.clone(),
        body: row.body.clone(),
        status: row.status.clone(),
        stance: row.stance.clone(),
        revision: non_neg_u64(row.revision, "negative message revision")?,
        created_at: row.created_at.clone(),
        evidence_ids,
        linked_contribution_ids,
        latency_ms,
        latency_display,
        dissent,
        query,
        root_contribution_id: row.root_contribution_id.clone(),
        parent_contribution_id: row.parent_contribution_id.clone(),
        audience,
        addressed_principal_ids,
        turn_id: row.turn_id.clone(),
        bot_run_id: row.bot_run_id.clone(),
        handoff,
        pinned_by_me,
        pinned_in_room,
        in_collapsed_thread,
        linked_briefing_artifact_id: None,
        humans_only,
    })
}

async fn load_handoff_summary_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    handoff_id: &str,
) -> Result<Option<HandoffSummaryRecord>, MessageStoreError> {
    let row: Option<HandoffRow> = sqlx::query_as(
        "SELECT handoff_id, turn_id, room_id, requester_principal_id, target_principal_id, \
                task, parent_run_id, originating_message_id, child_run_id, \
                result_contribution_id, hop_depth, status, rejection_reason, created_at \
         FROM room_handoffs \
         WHERE room_id = ? AND handoff_id = ?",
    )
    .bind(room_id.as_str())
    .bind(handoff_id)
    .fetch_optional(conn)
    .await?;

    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(HandoffSummaryRecord {
        handoff_id: row.handoff_id,
        turn_id: row.turn_id,
        room_id: row.room_id,
        requester_principal_id: row.requester_principal_id,
        target_principal_id: row.target_principal_id,
        task: row.task,
        parent_run_id: row.parent_run_id,
        originating_message_id: row.originating_message_id,
        child_run_id: row.child_run_id,
        result_contribution_id: row.result_contribution_id,
        hop_depth: u32::try_from(row.hop_depth)
            .map_err(|_| MessageStoreError::CorruptData("invalid handoff hop_depth"))?,
        status: row.status,
        rejection_reason: row.rejection_reason,
        created_at: row.created_at,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn insert_message_search_document(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    contribution_id: &str,
    room_seq: i64,
    author_principal_id: Option<&str>,
    author_display_name: &str,
    title: &str,
    body: &str,
    created_at: &str,
) -> Result<(), MessageStoreError> {
    let hit_id = derive_search_hit_id(room_id, contribution_id);
    sqlx::query(
        "INSERT INTO room_search_documents ( \
             hit_id, room_id, kind, entity_id, room_seq, author_principal_id, \
             author_display_name, title, body, created_at \
         ) VALUES (?, ?, 'message', ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&hit_id)
    .bind(room_id.as_str())
    .bind(contribution_id)
    .bind(room_seq)
    .bind(author_principal_id)
    .bind(author_display_name)
    .bind(title)
    .bind(body)
    .bind(created_at)
    .execute(conn)
    .await?;
    Ok(())
}

async fn next_message_order_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<i64, MessageStoreError> {
    let current: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(message_order), 0) FROM room_messages WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(conn)
    .await?;
    current
        .checked_add(1)
        .ok_or(MessageStoreError::CorruptData("message_order overflow"))
}

async fn next_bot_queue_position_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &str,
) -> Result<i64, MessageStoreError> {
    let current: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(queue_position), 0) \
         FROM room_bot_runs \
         WHERE room_id = ? AND bot_principal_id = ? AND status = 'queued'",
    )
    .bind(room_id.as_str())
    .bind(bot_principal_id)
    .fetch_one(conn)
    .await?;
    current
        .checked_add(1)
        .ok_or(MessageStoreError::CorruptData("queue_position overflow"))
}

async fn ensure_room_scoped_resource(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    created_at: &str,
) -> Result<(), MessageStoreError> {
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
         VALUES (?, NULL, ?, ?)",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .bind(created_at)
    .execute(conn)
    .await?;
    Ok(())
}

async fn advance_room_head(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bump_revision: bool,
) -> Result<(i64, i64), MessageStoreError> {
    let current: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let (next_revision, next_seq) = match current {
        Some((rev, seq)) => (
            if bump_revision {
                rev.checked_add(1)
                    .ok_or(MessageStoreError::CorruptData("room revision overflow"))?
            } else {
                rev.max(1)
            },
            seq.checked_add(1)
                .ok_or(MessageStoreError::CorruptData("room sequence overflow"))?,
        ),
        None => (1, 1),
    };

    if current.is_some() {
        sqlx::query(
            "UPDATE room_mutation_heads SET revision = ?, last_event_sequence = ? WHERE room_id = ?",
        )
        .bind(next_revision)
        .bind(next_seq)
        .bind(room_id.as_str())
        .execute(&mut *conn)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) VALUES (?, ?, ?)",
        )
        .bind(room_id.as_str())
        .bind(next_revision)
        .bind(next_seq)
        .execute(&mut *conn)
        .await?;
    }
    Ok((next_revision, next_seq))
}

#[allow(clippy::too_many_arguments)]
async fn append_durable_event(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    room_sequence: i64,
    event_type: &str,
    entity_id: &str,
    entity_revision: i64,
    cause_kind: &str,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
    payload: &serde_json::Value,
) -> Result<(), MessageStoreError> {
    let event_id = derive_event_id(room_id, room_sequence, event_type, occurred_at);
    let payload_json = serde_json::to_string(payload)
        .map_err(|_| MessageStoreError::CorruptData("failed to serialize event payload"))?;
    sqlx::query(
        "INSERT INTO durable_events ( \
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision, \
             cause_kind, actor_principal_id, occurred_at, payload_json \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(event_id)
    .bind(room_id.as_str())
    .bind(room_sequence)
    .bind(event_type)
    .bind(entity_id)
    .bind(entity_revision)
    .bind(cause_kind)
    .bind(actor_principal_id.map(PrincipalId::as_str))
    .bind(occurred_at)
    .bind(payload_json)
    .execute(conn)
    .await?;
    Ok(())
}

async fn load_receipt_json(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
) -> Result<Option<String>, MessageStoreError> {
    let json: Option<String> = sqlx::query_scalar(
        "SELECT state_json FROM resource_states WHERE resource_id = ? AND room_id = ?",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .fetch_optional(conn)
    .await?;
    Ok(json)
}

#[allow(clippy::too_many_arguments)]
async fn store_receipt_and_idempotency<T: Serialize>(
    tx: &mut Transaction<'_, sqlx::Sqlite>,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    operation: &str,
    key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    receipt_id: &str,
    receipt: &T,
    room_revision: i64,
    entity_revision: i64,
    first_event_sequence: i64,
    last_event_sequence: i64,
    now: &str,
) -> Result<(), MessageStoreError> {
    ensure_room_scoped_resource(tx, room_id, receipt_id, now).await?;
    let state_json = serde_json::to_string(receipt)
        .map_err(|_| MessageStoreError::CorruptData("failed to serialize receipt"))?;
    sqlx::query(
        "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
         VALUES (?, ?, 1, ?, ?)",
    )
    .bind(receipt_id)
    .bind(room_id.as_str())
    .bind(&state_json)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    insert_record(
        tx,
        NewIdempotencyRecord {
            principal_id: actor_principal_id,
            room_id,
            operation,
            key,
            request_fingerprint: fingerprint,
            resource_id: receipt_id,
            room_revision,
            entity_revision: entity_revision.max(1),
            first_event_sequence,
            last_event_sequence,
            created_at: now,
        },
    )
    .await?;
    Ok(())
}

// ============================================================================
// Validation, fingerprinting & deterministic ID derivation
// ============================================================================

fn validate_message_body(body: &str) -> Result<(), MessageStoreError> {
    let char_len = body.chars().count();
    if body.trim().is_empty() || char_len == 0 || char_len > MAX_MESSAGE_BODY_CHARS {
        return Err(validation_error(
            "body",
            "invalid_length",
            "Message body must be non-blank and at most 8000 characters.",
        ));
    }
    Ok(())
}

/// Validates a `@mention` handle matching `^@[A-Za-z0-9][A-Za-z0-9_.-]{0,62}$`.
pub fn is_valid_mention_handle(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix('@') else {
        return false;
    };
    let bytes = rest.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn validate_unique_principal_list(
    ids: &[PrincipalId],
    field: &'static str,
) -> Result<(), MessageStoreError> {
    let mut seen = BTreeSet::new();
    for id in ids {
        if !seen.insert(id.as_str()) {
            return Err(validation_error(
                field,
                "duplicate_item",
                "Principal identifier list must not contain duplicates.",
            ));
        }
    }
    Ok(())
}

fn validate_addressing_selection(selection: &AddressingSelection) -> Result<(), MessageStoreError> {
    validate_unique_principal_list(
        &selection.selected_principal_ids,
        "addressing.selected_principal_ids",
    )?;
    let mut seen_handles = BTreeSet::new();
    for handle in &selection.mention_handles {
        if !is_valid_mention_handle(handle) {
            return Err(validation_error(
                "addressing.mention_handles",
                "invalid_handle",
                "Mention handles must start with @ followed by 1 to 63 valid handle characters.",
            ));
        }
        if !seen_handles.insert(handle.as_str()) {
            return Err(validation_error(
                "addressing.mention_handles",
                "duplicate_item",
                "Mention handles list must not contain duplicates.",
            ));
        }
    }
    Ok(())
}

fn parse_message_cursor(raw: &str) -> Result<i64, MessageStoreError> {
    let valid_chars = !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'=' | b'-'));
    if !valid_chars {
        return Err(validation_error(
            "cursor",
            "invalid_cursor",
            "Pagination cursor is invalid.",
        ));
    }
    let Some(digits) = raw.strip_prefix("ord_") else {
        return Err(validation_error(
            "cursor",
            "invalid_cursor",
            "Pagination cursor is invalid.",
        ));
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(validation_error(
            "cursor",
            "invalid_cursor",
            "Pagination cursor is invalid.",
        ));
    }
    let order = digits.parse::<i64>().map_err(|_| {
        validation_error("cursor", "invalid_cursor", "Pagination cursor is invalid.")
    })?;
    if order < 1 {
        return Err(validation_error(
            "cursor",
            "invalid_cursor",
            "Pagination cursor is invalid.",
        ));
    }
    Ok(order)
}

fn hash_len_str(hasher: &mut Sha256, s: &str) {
    hasher.update((s.len() as u64).to_be_bytes());
    hasher.update(s.as_bytes());
}

fn fingerprint_create_message(cmd: &CreateMessageCommand) -> RequestFingerprint {
    let mut hasher = Sha256::new();
    hash_len_str(&mut hasher, "terminalq:roomMessageCreate:v1");
    hash_len_str(&mut hasher, cmd.room_id.as_str());
    hash_len_str(&mut hasher, &cmd.body);
    match cmd.parent_contribution_id.as_ref() {
        Some(parent) => {
            hasher.update([1]);
            hash_len_str(&mut hasher, parent.as_str());
        }
        None => hasher.update([0]),
    }
    match cmd.starter_id.as_deref() {
        Some(starter) => {
            hasher.update([1]);
            hash_len_str(&mut hasher, starter);
        }
        None => hasher.update([0]),
    }
    hash_len_str(&mut hasher, cmd.addressing.mode.as_str());
    let sorted_ids: BTreeSet<&str> = cmd
        .addressing
        .selected_principal_ids
        .iter()
        .map(PrincipalId::as_str)
        .collect();
    hasher.update((sorted_ids.len() as u64).to_be_bytes());
    for id in sorted_ids {
        hash_len_str(&mut hasher, id);
    }
    let sorted_handles: BTreeSet<String> = cmd
        .addressing
        .mention_handles
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    hasher.update((sorted_handles.len() as u64).to_be_bytes());
    for handle in sorted_handles {
        hash_len_str(&mut hasher, &handle);
    }
    hasher.update([u8::from(cmd.addressing.broadcast_confirmed)]);
    hasher.update([u8::from(cmd.addressing.desk_convened)]);
    hasher.update([u8::from(cmd.addressing.humans_only)]);
    hasher.update(cmd.expected_roster_revision.to_be_bytes());
    hasher.update(cmd.expected_policy_revision.to_be_bytes());
    RequestFingerprint::from_sha256(hasher.finalize().into())
}

async fn derive_contribution_id(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor: &PrincipalId,
    key: &IdempotencyKey,
) -> Result<ContributionId, MessageStoreError> {
    for attempt in 0_u32..16 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:room_message_id:v1\0");
        hasher.update(room_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(actor.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(key.as_str().as_bytes());
        if attempt > 0 {
            hasher.update(b"\0");
            hasher.update(attempt.to_be_bytes());
        }
        let digest = hasher.finalize();
        let candidate = format!("ctb_{}", encode_hex(&digest[..12]));
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_messages WHERE contribution_id = ?)",
        )
        .bind(&candidate)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return ContributionId::parse(candidate)
                .map_err(|_| MessageStoreError::CorruptData("derived contribution_id invalid"));
        }
    }
    Err(MessageStoreError::CorruptData(
        "unable to allocate unique contribution_id",
    ))
}

async fn derive_bot_contribution_id(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &PrincipalId,
    room_seq: i64,
    message_order: i64,
) -> Result<ContributionId, MessageStoreError> {
    for attempt in 0_u32..16 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:bot_message_id:v1\0");
        hasher.update(room_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(bot_principal_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(room_seq.to_be_bytes());
        hasher.update(message_order.to_be_bytes());
        if attempt > 0 {
            hasher.update(attempt.to_be_bytes());
        }
        let digest = hasher.finalize();
        let candidate = format!("ctb_{}", encode_hex(&digest[..12]));
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_messages WHERE contribution_id = ?)",
        )
        .bind(&candidate)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return ContributionId::parse(candidate).map_err(|_| {
                MessageStoreError::CorruptData("derived bot contribution_id invalid")
            });
        }
    }
    Err(MessageStoreError::CorruptData(
        "unable to allocate unique bot contribution_id",
    ))
}

async fn derive_turn_id(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    trigger_contribution_id: &str,
    key: &IdempotencyKey,
) -> Result<String, MessageStoreError> {
    for attempt in 0_u32..16 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:room_turn_id:v1\0");
        hasher.update(room_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(trigger_contribution_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(key.as_str().as_bytes());
        if attempt > 0 {
            hasher.update(attempt.to_be_bytes());
        }
        let digest = hasher.finalize();
        let candidate = format!("trn_{}", encode_hex(&digest[..12]));
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM room_turns WHERE turn_id = ?)")
                .bind(&candidate)
                .fetch_one(&mut *conn)
                .await?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(MessageStoreError::CorruptData(
        "unable to allocate unique turn_id",
    ))
}

async fn derive_run_id(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    turn_id: &str,
    bot_principal_id: &str,
    index: u32,
) -> Result<String, MessageStoreError> {
    for attempt in 0_u32..16 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:room_bot_run_id:v1\0");
        hasher.update(room_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(turn_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(bot_principal_id.as_bytes());
        hasher.update(index.to_be_bytes());
        if attempt > 0 {
            hasher.update(attempt.to_be_bytes());
        }
        let digest = hasher.finalize();
        let candidate = format!("run_{}", encode_hex(&digest[..12]));
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM room_bot_runs WHERE run_id = ?)")
                .bind(&candidate)
                .fetch_one(&mut *conn)
                .await?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(MessageStoreError::CorruptData(
        "unable to allocate unique run_id",
    ))
}

fn derive_search_hit_id(room_id: &RoomId, contribution_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:room_search_hit:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(contribution_id.as_bytes());
    let digest = hasher.finalize();
    format!("hit_{}", encode_hex(&digest[..12]))
}

fn derive_event_id(
    room_id: &RoomId,
    room_sequence: i64,
    event_type: &str,
    occurred_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:room_message_event_id:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(room_sequence.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(event_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    format!("evt_{}", encode_hex(&digest[..12]))
}

fn derive_receipt_id(
    room_id: &RoomId,
    actor: &PrincipalId,
    operation: &str,
    key: &IdempotencyKey,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:room_message_receipt_id:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(actor.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(operation.as_bytes());
    hasher.update(b"\0");
    hasher.update(key.as_str().as_bytes());
    let digest = hasher.finalize();
    format!("rcp_{}", encode_hex(&digest[..12]))
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn parse_utc_epoch_secs(value: &str) -> Result<u64, MessageStoreError> {
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || bytes.get(10) != Some(&b'T')
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
        || bytes.last() != Some(&b'Z')
    {
        return Err(MessageStoreError::CorruptData("invalid UTC timestamp"));
    }
    let dt = DateTime::parse_from_rfc3339(value)
        .map_err(|_| MessageStoreError::CorruptData("invalid RFC3339 timestamp"))?;
    u64::try_from(dt.timestamp())
        .map_err(|_| MessageStoreError::CorruptData("timestamp precedes epoch"))
}

fn non_neg_u64(value: i64, label: &'static str) -> Result<u64, MessageStoreError> {
    u64::try_from(value).map_err(|_| MessageStoreError::CorruptData(label))
}

fn validation_error(
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> MessageStoreError {
    MessageStoreError::Validation(vec![RoomValidationError::new(field, code, message)])
}
