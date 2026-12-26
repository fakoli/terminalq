//! Separate append-only redacted runtime audit store (`runtime_audit_records`)
//! (`terminalq-03-runtime:T311`, R017).
//!
//! Records principal, bot version, authorizer, policy decision, policy revision,
//! tool version, run, execution generation, tool call, approval and outcome
//! without ever persisting private reasoning, prompt bodies, raw process
//! streams, credentials, personal paths or private network identities.
//! Post-revocation reads retain permitted historical attribution while
//! withholding restricted summary details.

#![forbid(unsafe_code)]

use crate::runtime_bots::{
    RuntimeConflictCode, RuntimeValidationError, derive_audit_event_id,
    is_valid_contract_identifier, is_valid_dotted_code, is_valid_runtime_slug, principal_kind_tx,
    room_exists_tx, validate_utc_timestamp,
};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};
use std::fmt;
use std::net::Ipv6Addr;
use std::str::FromStr;
use terminalq_domain::approval::ApprovalId;
use terminalq_domain::bot::{BotId, BotVersion, ToolId, ToolVersion};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::contains_sensitive_marker;
use terminalq_domain::room::{ResourceId, RoomId};

/// Maximum UTF-8 character length of `runtime_audit_records.outcome_summary`.
pub const MAX_AUDIT_OUTCOME_SUMMARY_CHARS: usize = 240;

/// Maximum page size accepted by [`RuntimeAuditStore::list_events`].
pub const MAX_AUDIT_LIST_LIMIT: usize = 100;

/// Default page size used when [`RuntimeAuditQuery::limit`] is omitted.
pub const DEFAULT_AUDIT_LIST_LIMIT: usize = 50;

/// Safe summary projected on post-revocation reads when restricted details are withheld.
pub const WITHHELD_AFTER_REVOCATION_SUMMARY: &str = "[withheld after revocation]";

const MAX_CURSOR_LEN: usize = 128;

/// Forbidden private-reasoning, prompt, raw-stream and credential markers
/// rejected/redacted from all runtime receipts and audit summaries.
const FORBIDDEN_RUNTIME_MARKERS: &[&str] = &[
    "<think>",
    "</think>",
    "<reasoning>",
    "</reasoning>",
    "chain_of_thought",
    "chain-of-thought",
    "private_reasoning",
    "hidden_instruction",
    "system_prompt",
    "prompt_body",
    "raw_prompt",
    "user_prompt:",
    "assistant_prompt:",
    "raw_process_stream",
    "raw_stream",
    "stdout:",
    "stderr:",
    "-----begin ",
    "bearer ",
    "authorization:",
    "cookie:",
    "set-cookie:",
    "x-api-key",
    "api_key",
    "apikey",
    "password=",
    "passwd=",
    "secret=",
    "access_token",
    "refresh_token",
    "session_token",
    "id_token",
];

const FORBIDDEN_HOST_SUFFIXES: &[&str] = &[".ts.net", ".local", ".internal", ".home.arpa"];

/// Returns `true` if `text` contains any control characters, credentials,
/// private reasoning, prompt bodies, raw process streams, personal filesystem
/// paths, URL userinfo or private/tailnet host addresses.
pub fn contains_forbidden_runtime_content(text: &str) -> bool {
    if text.chars().any(char::is_control) {
        return true;
    }
    if contains_sensitive_marker(text) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("/users/")
        || lower.contains("/home/")
        || lower.contains("c:\\users\\")
        || lower.contains("c:/users/")
        || lower.contains("file://")
    {
        return true;
    }
    if FORBIDDEN_RUNTIME_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return true;
    }
    if contains_url_userinfo(text) {
        return true;
    }
    if contains_private_host_or_tailnet(&lower) {
        return true;
    }
    false
}

fn contains_url_userinfo(value: &str) -> bool {
    for (idx, _) in value.match_indices("://") {
        let rest = &value[idx + 3..];
        let authority = rest
            .split(['/', '?', '#', ' ', '\t', '\r', '\n'])
            .next()
            .unwrap_or("");
        if authority.contains('@') {
            return true;
        }
    }
    false
}

fn contains_private_host_or_tailnet(lower: &str) -> bool {
    for suffix in FORBIDDEN_HOST_SUFFIXES {
        let mut offset = 0;
        while let Some(pos) = lower[offset..].find(suffix) {
            let start = offset + pos;
            let end = start + suffix.len();
            let left_is_host_char =
                start > 0 && lower.as_bytes()[start - 1].is_ascii_alphanumeric();
            let right_is_boundary =
                end == lower.len() || !lower.as_bytes()[end].is_ascii_alphanumeric();
            if left_is_host_char && right_is_boundary {
                return true;
            }
            offset = end;
        }
    }

    // Detect private/tailnet/link-local IPv4 literals
    // (100.64.0.0/10, 10.0.0.0/8, 192.168.0.0/16, 172.16.0.0/12, 169.254.0.0/16).
    for token in lower.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
        if let Some(octets) = parse_ipv4_octets(token) {
            if is_private_or_tailnet_ipv4(octets) {
                return true;
            }
        }
    }

    // Detect IPv6 ULA/Tailscale (fc00::/7, including fd7a:115c:a1e0::/48),
    // IPv6 link-local (fe80::/10), and IPv4-mapped private/tailnet addresses.
    for raw_token in lower.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | '(' | ')' | '<' | '>' | '/')
    }) {
        if !raw_token.contains(':') {
            continue;
        }
        if contains_private_or_tailnet_ipv6_token(raw_token) {
            return true;
        }
    }
    false
}

fn is_private_or_tailnet_ipv4([a, b, _c, _d]: [u8; 4]) -> bool {
    let is_tailnet_cgnat = a == 100 && (64..=127).contains(&b);
    let is_rfc1918 = a == 10 || (a == 192 && b == 168) || (a == 172 && (16..=31).contains(&b));
    let is_link_local = a == 169 && b == 254;
    is_tailnet_cgnat || is_rfc1918 || is_link_local
}

fn contains_private_or_tailnet_ipv6_token(raw_token: &str) -> bool {
    let candidate = if let Some(rest) = raw_token.strip_prefix('[') {
        match rest.split_once(']') {
            Some((inner, _after)) => inner,
            None => rest,
        }
    } else {
        raw_token.trim_matches(|c: char| !c.is_ascii_hexdigit() && c != ':')
    };
    let candidate = candidate.split('%').next().unwrap_or(candidate);
    if let Ok(addr) = Ipv6Addr::from_str(candidate) {
        return is_private_or_tailnet_ipv6(addr);
    }
    false
}

fn is_private_or_tailnet_ipv6(addr: Ipv6Addr) -> bool {
    let seg0 = addr.segments()[0];
    let is_ula = (seg0 & 0xfe00) == 0xfc00; // fc00::/7 (includes Tailscale fd7a:115c:a1e0::/48)
    let is_link_local = (seg0 & 0xffc0) == 0xfe80; // fe80::/10
    if is_ula || is_link_local {
        return true;
    }
    if let Some(mapped_v4) = addr.to_ipv4_mapped() {
        return is_private_or_tailnet_ipv4(mapped_v4.octets());
    }
    false
}

fn parse_ipv4_octets(token: &str) -> Option<[u8; 4]> {
    let mut parts = token.split('.');
    let a = parts.next()?.parse::<u8>().ok()?;
    let b = parts.next()?.parse::<u8>().ok()?;
    let c = parts.next()?.parse::<u8>().ok()?;
    let d = parts.next()?.parse::<u8>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some([a, b, c, d])
}

/// Sanitizes an audit summary so zero private reasoning, prompt bodies, raw
/// streams, credentials, personal paths or private network addresses are ever
/// written into `runtime_audit_records`.
pub fn sanitize_audit_summary(raw_summary: &str, outcome_code: &str) -> String {
    let trimmed = raw_summary.trim();
    if trimmed.is_empty() || contains_forbidden_runtime_content(trimmed) {
        let safe_code = if is_valid_dotted_code(outcome_code)
            && !contains_forbidden_runtime_content(outcome_code)
        {
            outcome_code
        } else {
            "redacted"
        };
        return truncate_chars(
            &format!("[redacted: {safe_code}]"),
            MAX_AUDIT_OUTCOME_SUMMARY_CHARS,
        );
    }
    truncate_chars(trimmed, MAX_AUDIT_OUTCOME_SUMMARY_CHARS)
}

pub(crate) fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        value.to_owned()
    } else {
        value.chars().take(max_chars).collect()
    }
}

pub(crate) fn validate_safe_public_text(
    value: &str,
    field: &'static str,
    max_chars: usize,
) -> Result<String, RuntimeValidationError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(RuntimeValidationError::new(
            field,
            "blank_text",
            "field must not be blank",
        ));
    }
    if trimmed.chars().count() > max_chars {
        return Err(RuntimeValidationError::new(
            field,
            "text_too_long",
            "field exceeds maximum character length",
        ));
    }
    if contains_forbidden_runtime_content(value) {
        return Err(RuntimeValidationError::new(
            field,
            "forbidden_content",
            "field contains redacted credentials, private reasoning, raw streams, prompt bodies or private host/path data",
        ));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn parse_rfc3339_utc_epoch_ms(
    value: &str,
    field: &'static str,
) -> Result<(DateTime<chrono::FixedOffset>, u64), RuntimeValidationError> {
    let dt = validate_utc_timestamp(value, field)?;
    let millis = dt.timestamp_millis();
    let millis_u64 = u64::try_from(millis).map_err(|_| {
        RuntimeValidationError::new(
            field,
            "invalid_timestamp",
            "timestamp must not precede 1970-01-01T00:00:00Z",
        )
    })?;
    Ok((dt, millis_u64))
}

/// Classification of a redacted runtime audit record matching
/// `contracts/openapi.yaml` `RuntimeAuditActionKind` and `runtime_audit_records.action_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeAuditActionKind {
    BotRegistered,
    BotVersionPublished,
    BotStatusChanged,
    RunStarted,
    RunTransitioned,
    RunCancelled,
    RunRecovered,
    ToolManifestRegistered,
    ToolManifestStatusChanged,
    ToolCallRequested,
    ToolCallAuthorized,
    ToolCallDenied,
    ToolCallCompleted,
    ToolCallFailed,
    ApprovalRequested,
    ApprovalDecided,
    ApprovalConsumed,
    ApprovalRejected,
    DisclosureChecked,
    OutputValidated,
    OutputRejected,
}

impl RuntimeAuditActionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BotRegistered => "bot_registered",
            Self::BotVersionPublished => "bot_version_published",
            Self::BotStatusChanged => "bot_status_changed",
            Self::RunStarted => "run_started",
            Self::RunTransitioned => "run_transitioned",
            Self::RunCancelled => "run_cancelled",
            Self::RunRecovered => "run_recovered",
            Self::ToolManifestRegistered => "tool_manifest_registered",
            Self::ToolManifestStatusChanged => "tool_manifest_status_changed",
            Self::ToolCallRequested => "tool_call_requested",
            Self::ToolCallAuthorized => "tool_call_authorized",
            Self::ToolCallDenied => "tool_call_denied",
            Self::ToolCallCompleted => "tool_call_completed",
            Self::ToolCallFailed => "tool_call_failed",
            Self::ApprovalRequested => "approval_requested",
            Self::ApprovalDecided => "approval_decided",
            Self::ApprovalConsumed => "approval_consumed",
            Self::ApprovalRejected => "approval_rejected",
            Self::DisclosureChecked => "disclosure_checked",
            Self::OutputValidated => "output_validated",
            Self::OutputRejected => "output_rejected",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "bot_registered" => Some(Self::BotRegistered),
            "bot_version_published" => Some(Self::BotVersionPublished),
            "bot_status_changed" => Some(Self::BotStatusChanged),
            "run_started" => Some(Self::RunStarted),
            "run_transitioned" => Some(Self::RunTransitioned),
            "run_cancelled" => Some(Self::RunCancelled),
            "run_recovered" => Some(Self::RunRecovered),
            "tool_manifest_registered" => Some(Self::ToolManifestRegistered),
            "tool_manifest_status_changed" => Some(Self::ToolManifestStatusChanged),
            "tool_call_requested" => Some(Self::ToolCallRequested),
            "tool_call_authorized" => Some(Self::ToolCallAuthorized),
            "tool_call_denied" => Some(Self::ToolCallDenied),
            "tool_call_completed" => Some(Self::ToolCallCompleted),
            "tool_call_failed" => Some(Self::ToolCallFailed),
            "approval_requested" => Some(Self::ApprovalRequested),
            "approval_decided" => Some(Self::ApprovalDecided),
            "approval_consumed" => Some(Self::ApprovalConsumed),
            "approval_rejected" => Some(Self::ApprovalRejected),
            "disclosure_checked" => Some(Self::DisclosureChecked),
            "output_validated" => Some(Self::OutputValidated),
            "output_rejected" => Some(Self::OutputRejected),
            _ => None,
        }
    }
}

impl fmt::Display for RuntimeAuditActionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Policy enforcement outcome recorded in `runtime_audit_records.policy_decision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePolicyDecision {
    Allow,
    Deny,
    RequireApproval,
    Redact,
    FailClosed,
}

impl RuntimePolicyDecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::RequireApproval => "require_approval",
            Self::Redact => "redact",
            Self::FailClosed => "fail_closed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            "require_approval" => Some(Self::RequireApproval),
            "redact" => Some(Self::Redact),
            "fail_closed" => Some(Self::FailClosed),
            _ => None,
        }
    }
}

impl fmt::Display for RuntimePolicyDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Authorized reviewer role for reading redacted runtime audit records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditViewerScope {
    /// Application operator authorized to inspect redacted cross-room audit history.
    Operator,
    /// Human principal authorized for active rooms and their own historical attribution.
    Principal,
}

/// Append-only redacted runtime audit entry matching OpenAPI `RuntimeAuditEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeAuditRecord {
    pub audit_event_id: String,
    pub room_id: Option<String>,
    pub principal_id: String,
    pub authorizer_principal_id: Option<String>,
    pub bot_id: Option<String>,
    pub bot_version: Option<u32>,
    pub run_id: Option<String>,
    pub execution_generation: Option<u64>,
    pub tool_id: Option<String>,
    pub tool_version: Option<String>,
    pub tool_call_id: Option<String>,
    pub approval_id: Option<String>,
    pub action_kind: RuntimeAuditActionKind,
    pub policy_decision: RuntimePolicyDecision,
    pub policy_revision: u64,
    pub outcome_code: String,
    pub outcome_summary: String,
    pub redacted: bool,
    pub occurred_at: String,
}

impl RuntimeAuditRecord {
    /// Returns `true` when this read projection withheld restricted summary
    /// details after revocation while preserving permitted historical attribution.
    pub fn is_post_revocation_withheld(&self) -> bool {
        self.outcome_summary == WITHHELD_AFTER_REVOCATION_SUMMARY
    }
}

/// Paginated response matching OpenAPI `RuntimeAuditEventList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeAuditListRecord {
    pub items: Vec<RuntimeAuditRecord>,
    pub next_cursor: Option<String>,
    pub total: u64,
}

/// Command to append one redacted runtime audit entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordRuntimeAuditCommand {
    pub audit_event_id: Option<String>,
    pub room_id: Option<RoomId>,
    pub principal_id: PrincipalId,
    pub authorizer_principal_id: Option<PrincipalId>,
    pub bot_id: Option<BotId>,
    pub bot_version: Option<BotVersion>,
    pub run_id: Option<BotRunId>,
    pub execution_generation: Option<ExecutionGeneration>,
    pub tool_id: Option<ToolId>,
    pub tool_version: Option<ToolVersion>,
    pub tool_call_id: Option<ResourceId>,
    pub approval_id: Option<ApprovalId>,
    pub action_kind: RuntimeAuditActionKind,
    pub policy_decision: RuntimePolicyDecision,
    pub policy_revision: Revision,
    pub outcome_code: String,
    pub outcome_summary: String,
    pub occurred_at: String,
}

/// Query parameters matching `GET /api/v1/audit/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeAuditQuery {
    pub viewer_principal_id: PrincipalId,
    pub viewer_scope: AuditViewerScope,
    pub room_id: Option<RoomId>,
    pub run_id: Option<BotRunId>,
    pub bot_id: Option<BotId>,
    pub tool_id: Option<ToolId>,
    pub principal_id: Option<PrincipalId>,
    pub approval_id: Option<ApprovalId>,
    pub tool_call_id: Option<ResourceId>,
    pub action_kind: Option<RuntimeAuditActionKind>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

/// Controlled failures returned by [`RuntimeAuditStore`].
#[derive(Debug)]
pub enum RuntimeAuditStoreError {
    Validation(Vec<RuntimeValidationError>),
    Conflict {
        code: RuntimeConflictCode,
        detail: String,
    },
    Forbidden(String),
    NotFound(String),
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for RuntimeAuditStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(
                    f,
                    "runtime audit validation failed ({} error(s))",
                    errors.len()
                )
            }
            Self::Conflict { code, detail } => {
                write!(f, "runtime audit conflict ({code}): {detail}")
            }
            Self::Forbidden(detail) => write!(f, "forbidden: {detail}"),
            Self::NotFound(detail) => write!(f, "not found: {detail}"),
            Self::Storage(error) => write!(f, "runtime audit storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt runtime audit data: {detail}"),
        }
    }
}

impl std::error::Error for RuntimeAuditStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for RuntimeAuditStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

#[derive(sqlx::FromRow)]
struct RuntimeAuditRow {
    audit_event_id: String,
    room_id: Option<String>,
    principal_id: String,
    authorizer_principal_id: Option<String>,
    bot_id: Option<String>,
    bot_version: Option<i64>,
    run_id: Option<String>,
    execution_generation: Option<i64>,
    tool_id: Option<String>,
    tool_version: Option<String>,
    tool_call_id: Option<String>,
    approval_id: Option<String>,
    action_kind: String,
    policy_decision: String,
    policy_revision: i64,
    outcome_code: String,
    outcome_summary: String,
    redacted: i64,
    occurred_at: String,
}

#[derive(sqlx::FromRow)]
struct RuntimeAuditListRow {
    audit_event_id: String,
    room_id: Option<String>,
    principal_id: String,
    authorizer_principal_id: Option<String>,
    bot_id: Option<String>,
    bot_version: Option<i64>,
    run_id: Option<String>,
    execution_generation: Option<i64>,
    tool_id: Option<String>,
    tool_version: Option<String>,
    tool_call_id: Option<String>,
    approval_id: Option<String>,
    action_kind: String,
    policy_decision: String,
    policy_revision: i64,
    outcome_code: String,
    outcome_summary: String,
    redacted: i64,
    occurred_at: String,
    withhold_details: i64,
}

const RUNTIME_AUDIT_SELECT_COLUMNS: &str = "audit_event_id, room_id, principal_id, \
    authorizer_principal_id, bot_id, bot_version, run_id, execution_generation, \
    tool_id, tool_version, tool_call_id, approval_id, action_kind, policy_decision, \
    policy_revision, outcome_code, outcome_summary, redacted, occurred_at";

const RUNTIME_AUDIT_ALIASED_COLUMNS: &str = "r.audit_event_id, r.room_id, r.principal_id, \
    r.authorizer_principal_id, r.bot_id, r.bot_version, r.run_id, r.execution_generation, \
    r.tool_id, r.tool_version, r.tool_call_id, r.approval_id, r.action_kind, r.policy_decision, \
    r.policy_revision, r.outcome_code, r.outcome_summary, r.redacted, r.occurred_at";

const RUNTIME_AUDIT_AUTH_FROM_WHERE: &str = "FROM runtime_audit_records r
    LEFT JOIN room_tombstones rt ON rt.room_id = r.room_id
    LEFT JOIN tool_calls tc ON tc.tool_call_id = r.tool_call_id
    LEFT JOIN approvals a ON a.approval_id = r.approval_id
    LEFT JOIN tool_calls atc ON atc.tool_call_id = a.tool_call_id
    LEFT JOIN service_bindings sb ON sb.binding_id = a.target_resource_id
    WHERE (?1 IS NULL OR r.room_id = ?1)
      AND (?2 IS NULL OR r.run_id = ?2)
      AND (?3 IS NULL OR r.bot_id = ?3)
      AND (?4 IS NULL OR r.tool_id = ?4)
      AND (?5 IS NULL OR r.principal_id = ?5)
      AND (?6 IS NULL OR r.approval_id = ?6)
      AND (?7 IS NULL OR r.tool_call_id = ?7)
      AND (?8 IS NULL OR r.action_kind = ?8)
      AND (
          ?9 = 1
          OR r.principal_id = ?10
          OR r.authorizer_principal_id = ?10
          OR (
              r.room_id IS NOT NULL
              AND rt.room_id IS NULL
              AND EXISTS(
                  SELECT 1 FROM room_members rm
                  WHERE rm.room_id = r.room_id AND rm.principal_id = ?10
              )
              AND NOT EXISTS(
                  SELECT 1 FROM room_member_details rmd
                  WHERE rmd.room_id = r.room_id
                    AND rmd.principal_id = ?10
                    AND rmd.status <> 'active'
              )
          )
          OR (
              a.approval_id IS NOT NULL
              AND (
                  a.owner_principal_id = ?10
                  OR a.acting_principal_id = ?10
                  OR a.authorizer_principal_id = ?10
              )
          )
          OR (
              r.run_id IS NOT NULL
              AND EXISTS(
                  SELECT 1 FROM bot_runs br
                  WHERE br.run_id = r.run_id AND br.initiating_principal_id = ?10
              )
          )
      )";

/// Cloneable SQLite store for separate append-only redacted `runtime_audit_records`.
#[derive(Debug, Clone)]
pub struct RuntimeAuditStore {
    pool: SqlitePool,
}

impl RuntimeAuditStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Appends one redacted runtime audit record inside a `BEGIN IMMEDIATE`
    /// transaction. Automatically redacts any private reasoning, prompt bodies,
    /// raw streams, credentials, personal paths or private network identities
    /// before persistence and fails closed if `authorizer_principal_id` is a bot.
    pub async fn append(
        &self,
        cmd: RecordRuntimeAuditCommand,
    ) -> Result<RuntimeAuditRecord, RuntimeAuditStoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let record = append_runtime_audit_record_tx(&mut tx, cmd).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Reads one redacted audit event if authorized for `viewer_principal_id`,
    /// withholding restricted details when the linked tool call, approval target,
    /// room or viewer membership has been revoked.
    pub async fn get_event_authorized(
        &self,
        viewer_principal_id: &PrincipalId,
        viewer_scope: AuditViewerScope,
        audit_event_id: &str,
    ) -> Result<RuntimeAuditRecord, RuntimeAuditStoreError> {
        if !is_valid_contract_identifier(audit_event_id) {
            return Err(RuntimeAuditStoreError::Validation(vec![
                RuntimeValidationError::new(
                    "audit_event_id",
                    "invalid_identifier",
                    "audit_event_id must be a valid contract identifier",
                ),
            ]));
        }

        let mut tx = self.pool.begin().await?;
        ensure_human_viewer_tx(&mut tx, viewer_principal_id).await?;

        let sql = format!(
            "SELECT {RUNTIME_AUDIT_SELECT_COLUMNS}
             FROM runtime_audit_records
             WHERE audit_event_id = ?"
        );
        let row: Option<RuntimeAuditRow> = sqlx::query_as(&sql)
            .bind(audit_event_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            return Err(RuntimeAuditStoreError::NotFound(format!(
                "runtime audit event {audit_event_id} not found"
            )));
        };

        let mut record = decode_audit_row(row)?;
        let access =
            evaluate_viewer_access_tx(&mut tx, viewer_principal_id, viewer_scope, &record).await?;
        tx.commit().await?;

        match access {
            AuditAccessDecision::Denied => Err(RuntimeAuditStoreError::Forbidden(
                "viewer is not authorized to inspect this runtime audit event".to_owned(),
            )),
            AuditAccessDecision::Allowed { withhold_details } => {
                if withhold_details {
                    record.outcome_summary = WITHHELD_AFTER_REVOCATION_SUMMARY.to_owned();
                }
                Ok(record)
            }
        }
    }

    /// Queries append-only redacted runtime audit history for an authorized
    /// human reviewer with deterministic cursor pagination and post-revocation
    /// detail withholding.
    pub async fn list_events(
        &self,
        query: RuntimeAuditQuery,
    ) -> Result<RuntimeAuditListRecord, RuntimeAuditStoreError> {
        let limit = match query.limit {
            Some(0) | Some(101..) => {
                return Err(RuntimeAuditStoreError::Validation(vec![
                    RuntimeValidationError::new(
                        "limit",
                        "out_of_range",
                        "limit must be between 1 and 100",
                    ),
                ]));
            }
            Some(n) => n,
            None => DEFAULT_AUDIT_LIST_LIMIT,
        };

        let parsed_cursor = match query.cursor.as_deref() {
            Some(raw) => Some(decode_audit_cursor(raw)?),
            None => None,
        };

        let mut tx = self.pool.begin().await?;
        ensure_human_viewer_tx(&mut tx, &query.viewer_principal_id).await?;

        let mut room_filter_active_member = false;
        if let Some(room_id) = query.room_id.as_ref() {
            if !room_exists_tx(&mut tx, room_id).await? {
                return Err(RuntimeAuditStoreError::NotFound(format!(
                    "room {room_id} not found"
                )));
            }
            if query.viewer_scope == AuditViewerScope::Principal {
                room_filter_active_member = is_active_room_member_tx(
                    &mut tx,
                    room_id.as_str(),
                    query.viewer_principal_id.as_str(),
                )
                .await?;
            }
        }

        let is_operator: i64 = match query.viewer_scope {
            AuditViewerScope::Operator => 1,
            AuditViewerScope::Principal => 0,
        };

        let count_sql = format!("SELECT COUNT(*) {RUNTIME_AUDIT_AUTH_FROM_WHERE}");
        let total_i64: i64 = sqlx::query_scalar(&count_sql)
            .bind(query.room_id.as_ref().map(RoomId::as_str))
            .bind(query.run_id.as_ref().map(BotRunId::as_str))
            .bind(query.bot_id.as_ref().map(BotId::as_str))
            .bind(query.tool_id.as_ref().map(ToolId::as_str))
            .bind(query.principal_id.as_ref().map(PrincipalId::as_str))
            .bind(query.approval_id.as_ref().map(ApprovalId::as_str))
            .bind(query.tool_call_id.as_ref().map(ResourceId::as_str))
            .bind(query.action_kind.map(RuntimeAuditActionKind::as_str))
            .bind(is_operator)
            .bind(query.viewer_principal_id.as_str())
            .fetch_one(&mut *tx)
            .await?;

        if query.room_id.is_some()
            && query.viewer_scope == AuditViewerScope::Principal
            && !room_filter_active_member
            && total_i64 == 0
        {
            return Err(RuntimeAuditStoreError::Forbidden(
                "viewer is not an active member of the requested room and has no permitted historical audit attribution".to_owned(),
            ));
        }

        let total = u64::try_from(total_i64)
            .map_err(|_| RuntimeAuditStoreError::CorruptData("negative audit record count"))?;

        let page_sql = format!(
            "SELECT {RUNTIME_AUDIT_ALIASED_COLUMNS},
                    CASE
                        WHEN r.policy_decision = 'redact'
                          OR rt.room_id IS NOT NULL
                          OR COALESCE(tc.post_revocation_redacted, 0) = 1
                          OR COALESCE(atc.post_revocation_redacted, 0) = 1
                          OR (
                              sb.binding_id IS NOT NULL
                              AND (sb.status <> 'connected' OR sb.vault_status <> 'available')
                          )
                          OR (
                              ?9 = 0
                              AND r.room_id IS NOT NULL
                              AND NOT (
                                  rt.room_id IS NULL
                                  AND EXISTS(
                                      SELECT 1 FROM room_members rm
                                      WHERE rm.room_id = r.room_id AND rm.principal_id = ?10
                                  )
                                  AND NOT EXISTS(
                                      SELECT 1 FROM room_member_details rmd
                                      WHERE rmd.room_id = r.room_id
                                        AND rmd.principal_id = ?10
                                        AND rmd.status <> 'active'
                                  )
                              )
                          )
                        THEN 1
                        ELSE 0
                    END AS withhold_details
             {RUNTIME_AUDIT_AUTH_FROM_WHERE}
               AND (
                   ?11 IS NULL
                   OR r.occurred_at > ?11
                   OR (r.occurred_at = ?11 AND r.audit_event_id > ?12)
               )
             ORDER BY r.occurred_at ASC, r.audit_event_id ASC
             LIMIT ?13"
        );
        let cursor_ts = parsed_cursor.as_ref().map(|(ts, _)| ts.as_str());
        let cursor_id = parsed_cursor.as_ref().map(|(_, id)| id.as_str());
        let fetch_limit = i64::try_from(limit + 1)
            .map_err(|_| RuntimeAuditStoreError::CorruptData("limit overflow"))?;

        let rows: Vec<RuntimeAuditListRow> = sqlx::query_as(&page_sql)
            .bind(query.room_id.as_ref().map(RoomId::as_str))
            .bind(query.run_id.as_ref().map(BotRunId::as_str))
            .bind(query.bot_id.as_ref().map(BotId::as_str))
            .bind(query.tool_id.as_ref().map(ToolId::as_str))
            .bind(query.principal_id.as_ref().map(PrincipalId::as_str))
            .bind(query.approval_id.as_ref().map(ApprovalId::as_str))
            .bind(query.tool_call_id.as_ref().map(ResourceId::as_str))
            .bind(query.action_kind.map(RuntimeAuditActionKind::as_str))
            .bind(is_operator)
            .bind(query.viewer_principal_id.as_str())
            .bind(cursor_ts)
            .bind(cursor_id)
            .bind(fetch_limit)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;

        let has_more = rows.len() > limit;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        for row in rows.into_iter().take(limit) {
            let withhold = row.withhold_details != 0;
            let mut record = decode_audit_row(RuntimeAuditRow {
                audit_event_id: row.audit_event_id,
                room_id: row.room_id,
                principal_id: row.principal_id,
                authorizer_principal_id: row.authorizer_principal_id,
                bot_id: row.bot_id,
                bot_version: row.bot_version,
                run_id: row.run_id,
                execution_generation: row.execution_generation,
                tool_id: row.tool_id,
                tool_version: row.tool_version,
                tool_call_id: row.tool_call_id,
                approval_id: row.approval_id,
                action_kind: row.action_kind,
                policy_decision: row.policy_decision,
                policy_revision: row.policy_revision,
                outcome_code: row.outcome_code,
                outcome_summary: row.outcome_summary,
                redacted: row.redacted,
                occurred_at: row.occurred_at,
            })?;
            if withhold || contains_forbidden_runtime_content(&record.outcome_summary) {
                record.outcome_summary = WITHHELD_AFTER_REVOCATION_SUMMARY.to_owned();
            }
            items.push(record);
        }
        let next_cursor = if has_more {
            items
                .last()
                .map(|last| encode_audit_cursor(&last.occurred_at, &last.audit_event_id))
                .transpose()?
        } else {
            None
        };

        Ok(RuntimeAuditListRecord {
            items,
            next_cursor,
            total,
        })
    }
}

/// Inserts a redacted `runtime_audit_records` row inside an already-open
/// `BEGIN IMMEDIATE` transaction. Shared across `runtime_audit`, `tool_calls`
/// and `approvals`.
pub(crate) async fn append_runtime_audit_record_tx(
    conn: &mut SqliteConnection,
    cmd: RecordRuntimeAuditCommand,
) -> Result<RuntimeAuditRecord, RuntimeAuditStoreError> {
    let mut errors = Vec::new();
    if let Some(ref id) = cmd.audit_event_id {
        if !is_valid_contract_identifier(id) {
            errors.push(RuntimeValidationError::new(
                "audit_event_id",
                "invalid_identifier",
                "audit_event_id must be a valid contract identifier",
            ));
        }
    }
    if cmd.bot_version.is_some() && cmd.bot_id.is_none() {
        errors.push(RuntimeValidationError::new(
            "bot_version",
            "missing_bot_id",
            "bot_version requires bot_id",
        ));
    }
    if cmd.tool_version.is_some() && cmd.tool_id.is_none() {
        errors.push(RuntimeValidationError::new(
            "tool_version",
            "missing_tool_id",
            "tool_version requires tool_id",
        ));
    }
    if !is_valid_dotted_code(&cmd.outcome_code) {
        errors.push(RuntimeValidationError::new(
            "outcome_code",
            "invalid_outcome_code",
            "outcome_code must match ^[a-z][a-z0-9_.]*$",
        ));
    }
    if cmd.outcome_summary.trim().is_empty() {
        errors.push(RuntimeValidationError::new(
            "outcome_summary",
            "blank_text",
            "outcome_summary must not be blank",
        ));
    }
    if let Err(err) = validate_utc_timestamp(&cmd.occurred_at, "occurred_at") {
        errors.push(err);
    }
    if let Some(ref tool_id) = cmd.tool_id {
        if !is_valid_runtime_slug(tool_id.as_str()) {
            errors.push(RuntimeValidationError::new(
                "tool_id",
                "invalid_tool_id",
                "tool_id must be a valid runtime slug",
            ));
        }
    }
    if !errors.is_empty() {
        return Err(RuntimeAuditStoreError::Validation(errors));
    }

    if principal_kind_tx(&mut *conn, &cmd.principal_id)
        .await?
        .is_none()
    {
        return Err(RuntimeAuditStoreError::NotFound(format!(
            "principal {} not found",
            cmd.principal_id
        )));
    }
    if let Some(ref authorizer) = cmd.authorizer_principal_id {
        match principal_kind_tx(&mut *conn, authorizer).await?.as_deref() {
            Some("human") => {}
            Some("bot") => {
                return Err(RuntimeAuditStoreError::Forbidden(
                    "bot principals cannot act as runtime audit authorizers".to_owned(),
                ));
            }
            Some(_) => {
                return Err(RuntimeAuditStoreError::CorruptData(
                    "unknown authorizer principal kind",
                ));
            }
            None => {
                return Err(RuntimeAuditStoreError::NotFound(format!(
                    "authorizer principal {} not found",
                    authorizer
                )));
            }
        }
    }

    if let Some(ref room_id) = cmd.room_id {
        if !room_exists_tx(&mut *conn, room_id).await? {
            return Err(RuntimeAuditStoreError::NotFound(format!(
                "room {} not found",
                room_id
            )));
        }
    }

    let safe_summary = sanitize_audit_summary(&cmd.outcome_summary, &cmd.outcome_code);

    let audit_event_id = match cmd.audit_event_id {
        Some(explicit) => {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM runtime_audit_records WHERE audit_event_id = ?)",
            )
            .bind(&explicit)
            .fetch_one(&mut *conn)
            .await?;
            if exists {
                return Err(RuntimeAuditStoreError::Conflict {
                    code: RuntimeConflictCode::VersionAlreadyExists,
                    detail: format!("runtime audit event {explicit} already exists"),
                });
            }
            explicit
        }
        None => {
            let next_seq: i64 =
                sqlx::query_scalar("SELECT COALESCE(MAX(rowid), 0) + 1 FROM runtime_audit_records")
                    .fetch_one(&mut *conn)
                    .await?;
            let discriminator = u64::try_from(next_seq).unwrap_or(0);
            let entity = cmd
                .approval_id
                .as_ref()
                .map(ApprovalId::as_str)
                .or_else(|| cmd.tool_call_id.as_ref().map(ResourceId::as_str))
                .or_else(|| cmd.run_id.as_ref().map(BotRunId::as_str))
                .or_else(|| cmd.bot_id.as_ref().map(BotId::as_str))
                .unwrap_or_else(|| cmd.principal_id.as_str());
            derive_audit_event_id(
                "audit",
                entity,
                cmd.action_kind.as_str(),
                &cmd.occurred_at,
                discriminator,
            )
        }
    };

    sqlx::query(
        "INSERT INTO runtime_audit_records (
            audit_event_id, room_id, principal_id, authorizer_principal_id,
            bot_id, bot_version, run_id, execution_generation,
            tool_id, tool_version, tool_call_id, approval_id,
            action_kind, policy_decision, policy_revision,
            outcome_code, outcome_summary, redacted, occurred_at
         ) VALUES (
            ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?
         )",
    )
    .bind(&audit_event_id)
    .bind(cmd.room_id.as_ref().map(RoomId::as_str))
    .bind(cmd.principal_id.as_str())
    .bind(
        cmd.authorizer_principal_id
            .as_ref()
            .map(PrincipalId::as_str),
    )
    .bind(cmd.bot_id.as_ref().map(BotId::as_str))
    .bind(cmd.bot_version.map(|v| i64::from(v.get())))
    .bind(cmd.run_id.as_ref().map(BotRunId::as_str))
    .bind(cmd.execution_generation.map(ExecutionGeneration::as_i64))
    .bind(cmd.tool_id.as_ref().map(ToolId::as_str))
    .bind(cmd.tool_version.as_ref().map(ToolVersion::as_str))
    .bind(cmd.tool_call_id.as_ref().map(ResourceId::as_str))
    .bind(cmd.approval_id.as_ref().map(ApprovalId::as_str))
    .bind(cmd.action_kind.as_str())
    .bind(cmd.policy_decision.as_str())
    .bind(cmd.policy_revision.as_i64())
    .bind(&cmd.outcome_code)
    .bind(&safe_summary)
    .bind(&cmd.occurred_at)
    .execute(conn)
    .await?;

    Ok(RuntimeAuditRecord {
        audit_event_id,
        room_id: cmd.room_id.map(|id| id.as_str().to_owned()),
        principal_id: cmd.principal_id.as_str().to_owned(),
        authorizer_principal_id: cmd.authorizer_principal_id.map(|id| id.as_str().to_owned()),
        bot_id: cmd.bot_id.map(|id| id.as_str().to_owned()),
        bot_version: cmd.bot_version.map(BotVersion::get),
        run_id: cmd.run_id.map(|id| id.as_str().to_owned()),
        execution_generation: cmd.execution_generation.map(ExecutionGeneration::get),
        tool_id: cmd.tool_id.map(|id| id.as_str().to_owned()),
        tool_version: cmd.tool_version.map(|v| v.as_str().to_owned()),
        tool_call_id: cmd.tool_call_id.map(|id| id.as_str().to_owned()),
        approval_id: cmd.approval_id.map(|id| id.as_str().to_owned()),
        action_kind: cmd.action_kind,
        policy_decision: cmd.policy_decision,
        policy_revision: cmd.policy_revision.get(),
        outcome_code: cmd.outcome_code,
        outcome_summary: safe_summary,
        redacted: true,
        occurred_at: cmd.occurred_at,
    })
}

enum AuditAccessDecision {
    Denied,
    Allowed { withhold_details: bool },
}

async fn ensure_human_viewer_tx(
    conn: &mut SqliteConnection,
    viewer_principal_id: &PrincipalId,
) -> Result<(), RuntimeAuditStoreError> {
    match principal_kind_tx(conn, viewer_principal_id)
        .await?
        .as_deref()
    {
        Some("human") => Ok(()),
        Some("bot") => Err(RuntimeAuditStoreError::Forbidden(
            "bot principals cannot read runtime audit history".to_owned(),
        )),
        Some(_) => Err(RuntimeAuditStoreError::CorruptData(
            "unknown viewer principal kind",
        )),
        None => Err(RuntimeAuditStoreError::NotFound(format!(
            "viewer principal {viewer_principal_id} not found"
        ))),
    }
}

pub(crate) async fn is_active_room_member_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    principal_id: &str,
) -> Result<bool, sqlx::Error> {
    let tombstoned: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM room_tombstones WHERE room_id = ?)")
            .bind(room_id)
            .fetch_one(&mut *conn)
            .await?;
    if tombstoned {
        return Ok(false);
    }
    let in_members: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ?)",
    )
    .bind(room_id)
    .bind(principal_id)
    .fetch_one(&mut *conn)
    .await?;
    if !in_members {
        return Ok(false);
    }
    let detail_inactive: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM room_member_details
             WHERE room_id = ? AND principal_id = ? AND status <> 'active'
         )",
    )
    .bind(room_id)
    .bind(principal_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(!detail_inactive)
}

async fn evaluate_viewer_access_tx(
    conn: &mut SqliteConnection,
    viewer_principal_id: &PrincipalId,
    viewer_scope: AuditViewerScope,
    record: &RuntimeAuditRecord,
) -> Result<AuditAccessDecision, RuntimeAuditStoreError> {
    let viewer = viewer_principal_id.as_str();
    let mut membership_revoked_view = false;

    match viewer_scope {
        AuditViewerScope::Operator => {}
        AuditViewerScope::Principal => {
            let direct_attribution = record.principal_id == viewer
                || record.authorizer_principal_id.as_deref() == Some(viewer);
            let linked_attribution =
                is_linked_historical_principal_tx(&mut *conn, viewer, record).await?;
            let is_active_member = match record.room_id.as_deref() {
                Some(room_id) => is_active_room_member_tx(&mut *conn, room_id, viewer).await?,
                None => false,
            };

            if is_active_member {
                // Active room member can inspect room audit trail (subject to artifact revocation below).
            } else if direct_attribution || linked_attribution {
                // Post-revocation / non-member historical attribution view:
                // retain attribution fields while withholding restricted summary details.
                if record.room_id.is_some() {
                    membership_revoked_view = true;
                }
            } else {
                return Ok(AuditAccessDecision::Denied);
            }
        }
    }

    let mut withhold_details = membership_revoked_view
        || record.policy_decision == RuntimePolicyDecision::Redact
        || contains_forbidden_runtime_content(&record.outcome_summary);

    if !withhold_details {
        if let Some(room_id) = record.room_id.as_deref() {
            let room_tombstoned: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_tombstones WHERE room_id = ?)",
            )
            .bind(room_id)
            .fetch_one(&mut *conn)
            .await?;
            if room_tombstoned {
                withhold_details = true;
            }
        }
    }

    if !withhold_details {
        if let Some(tool_call_id) = record.tool_call_id.as_deref() {
            let redacted: Option<i64> = sqlx::query_scalar(
                "SELECT post_revocation_redacted FROM tool_calls WHERE tool_call_id = ?",
            )
            .bind(tool_call_id)
            .fetch_optional(&mut *conn)
            .await?;
            if redacted == Some(1) {
                withhold_details = true;
            }
        }
    }

    if !withhold_details {
        if let Some(approval_id) = record.approval_id.as_deref() {
            let approval_redacted: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                     SELECT 1
                     FROM approvals a
                     LEFT JOIN tool_calls tc ON tc.tool_call_id = a.tool_call_id
                     LEFT JOIN service_bindings sb ON sb.binding_id = a.target_resource_id
                     WHERE a.approval_id = ?
                       AND (
                           COALESCE(tc.post_revocation_redacted, 0) = 1
                           OR (sb.binding_id IS NOT NULL AND (sb.status <> 'connected' OR sb.vault_status <> 'available'))
                       )
                 )",
            )
            .bind(approval_id)
            .fetch_one(&mut *conn)
            .await?;
            if approval_redacted {
                withhold_details = true;
            }
        }
    }

    Ok(AuditAccessDecision::Allowed { withhold_details })
}

async fn is_linked_historical_principal_tx(
    conn: &mut SqliteConnection,
    viewer: &str,
    record: &RuntimeAuditRecord,
) -> Result<bool, sqlx::Error> {
    if let Some(approval_id) = record.approval_id.as_deref() {
        let owns_approval: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM approvals
                 WHERE approval_id = ?
                   AND (owner_principal_id = ? OR acting_principal_id = ? OR authorizer_principal_id = ?)
             )",
        )
        .bind(approval_id)
        .bind(viewer)
        .bind(viewer)
        .bind(viewer)
        .fetch_one(&mut *conn)
        .await?;
        if owns_approval {
            return Ok(true);
        }
    }
    if let Some(run_id) = record.run_id.as_deref() {
        let initiated_run: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM bot_runs
                 WHERE run_id = ? AND initiating_principal_id = ?
             )",
        )
        .bind(run_id)
        .bind(viewer)
        .fetch_one(&mut *conn)
        .await?;
        if initiated_run {
            return Ok(true);
        }
    }
    Ok(false)
}

fn decode_audit_row(row: RuntimeAuditRow) -> Result<RuntimeAuditRecord, RuntimeAuditStoreError> {
    let action_kind = RuntimeAuditActionKind::parse(&row.action_kind).ok_or(
        RuntimeAuditStoreError::CorruptData("unknown runtime audit action_kind"),
    )?;
    let policy_decision = RuntimePolicyDecision::parse(&row.policy_decision).ok_or(
        RuntimeAuditStoreError::CorruptData("unknown runtime audit policy_decision"),
    )?;
    let policy_revision = u64::try_from(row.policy_revision).map_err(|_| {
        RuntimeAuditStoreError::CorruptData("negative runtime audit policy_revision")
    })?;
    let bot_version = row
        .bot_version
        .map(|v| {
            u32::try_from(v).ok().filter(|&val| val >= 1).ok_or(
                RuntimeAuditStoreError::CorruptData("invalid runtime audit bot_version"),
            )
        })
        .transpose()?;
    let execution_generation = row
        .execution_generation
        .map(|v| {
            u64::try_from(v).ok().filter(|&val| val >= 1).ok_or(
                RuntimeAuditStoreError::CorruptData("invalid runtime audit execution_generation"),
            )
        })
        .transpose()?;
    if row.redacted != 1 {
        return Err(RuntimeAuditStoreError::CorruptData(
            "runtime audit row is not marked redacted",
        ));
    }

    Ok(RuntimeAuditRecord {
        audit_event_id: row.audit_event_id,
        room_id: row.room_id,
        principal_id: row.principal_id,
        authorizer_principal_id: row.authorizer_principal_id,
        bot_id: row.bot_id,
        bot_version,
        run_id: row.run_id,
        execution_generation,
        tool_id: row.tool_id,
        tool_version: row.tool_version,
        tool_call_id: row.tool_call_id,
        approval_id: row.approval_id,
        action_kind,
        policy_decision,
        policy_revision,
        outcome_code: row.outcome_code,
        outcome_summary: row.outcome_summary,
        redacted: true,
        occurred_at: row.occurred_at,
    })
}

fn encode_audit_cursor(
    occurred_at: &str,
    audit_event_id: &str,
) -> Result<String, RuntimeAuditStoreError> {
    let encoded = format!("{occurred_at}={audit_event_id}");
    if encoded.len() > MAX_CURSOR_LEN || !is_valid_cursor_chars(&encoded) {
        return Err(RuntimeAuditStoreError::CorruptData(
            "encoded audit cursor violates contract pattern",
        ));
    }
    Ok(encoded)
}

fn decode_audit_cursor(raw: &str) -> Result<(String, String), RuntimeAuditStoreError> {
    if raw.is_empty() || raw.len() > MAX_CURSOR_LEN || !is_valid_cursor_chars(raw) {
        return Err(RuntimeAuditStoreError::Validation(vec![
            RuntimeValidationError::new(
                "cursor",
                "invalid_cursor",
                "cursor must match ^[A-Za-z0-9_.:=-]{1,128}$",
            ),
        ]));
    }
    let Some((ts, event_id)) = raw.split_once('=') else {
        return Err(RuntimeAuditStoreError::Validation(vec![
            RuntimeValidationError::new("cursor", "invalid_cursor", "malformed audit cursor"),
        ]));
    };
    validate_utc_timestamp(ts, "cursor")
        .map_err(|err| RuntimeAuditStoreError::Validation(vec![err]))?;
    if !is_valid_contract_identifier(event_id) {
        return Err(RuntimeAuditStoreError::Validation(vec![
            RuntimeValidationError::new("cursor", "invalid_cursor", "malformed audit cursor id"),
        ]));
    }
    Ok((ts.to_owned(), event_id.to_owned()))
}

pub(crate) fn is_valid_cursor_chars(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CURSOR_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'=' | b'-'))
}
