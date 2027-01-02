//! Independent content-free integrity-chained deletion & revocation journal
//! (`privacy-journal.sqlite3`, mode `0600`), tracked cross-surface purge
//! orchestration (`<= 1h` target), resumable `PurgeWorker`, retained-Brief
//! deleted-source redaction and anti-resurrection reconciliation
//! (`terminalq-04-memory-services:T410`).
//!
//! Enforces R013, R014, R015 and D004/D005/D008/D010:
//! - Maintains an independent, append-only, integrity-chained SQLite journal
//!   (`privacy-journal.sqlite3`, Unix mode `0600`, non-symlink, single hard
//!   link) outside restorable backup archives storing ONLY SHA-256 target and
//!   owner digests, closed enum reason codes, policy/revocation epochs, UTC
//!   timestamps and SHA-256 chain hashes — zero user content text.
//! - Makes forgotten memories and expired temporary rooms immediately
//!   unavailable for retrieval while recording durable per-surface purge
//!   progress across all 7 OpenAPI surfaces (`primary_store`, `fts5_index`,
//!   `embeddings`, `summaries`, `caches`, `derived_artifacts`,
//!   `replay_payloads`) with a `<= 3600s` (`1h`) target.
//! - Supports interrupted mid-cleanup execution and clean resumption after
//!   restart via [`PurgeWorker`] without ever re-exposing pending content or
//!   regressing completed surface states.
//! - Rewrites removed sources inside retained Briefs/snapshots into opaque
//!   `deleted` references without reconstructing removed content.
//! - Prevents reindexing, replay, retry, migration or backup restoration from
//!   resurrecting tombstoned memories, expired temporary rooms, revoked
//!   service bindings or revoked bot/room grants.

#![forbid(unsafe_code)]

use crate::disclosures::PrivacyDurableEvent;
use crate::events::{RedactedDeletionTombstone, redact_replay_payload_object_in_place};
use crate::memory_store::{
    DELETED_CITATION_LABEL, DELETED_CITATION_REASON, DeletionSurfaceProgressRecord,
    ForgetMemoryRequest, MemoryForgetOutcome, MemoryStore, MemoryStoreError,
};
use crate::service_bindings::PrivacyConflictCode;
use crate::tx::NewEvent;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use terminalq_domain::ids::{EventId, Revision};
use terminalq_domain::policy::{
    CallerIdentity, OperationKind, PolicyAuditRecord, PolicyDenial, PolicyDenialReason, PolicyMode,
    PolicyOutcome, PolicyService, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::{ResourceId, RoomId};

/// Independent content-free deletion and revocation journal filename (D010).
pub const PRIVACY_JOURNAL_FILENAME: &str = "privacy-journal.sqlite3";

/// Canonical format marker persisted in `privacy-journal.sqlite3`.
pub const PRIVACY_JOURNAL_FORMAT: &str = "terminalq-privacy-journal-v1";

/// Schema version of the independent privacy journal database.
pub const PRIVACY_JOURNAL_SCHEMA_VERSION: u32 = 1;

/// Maximum purge SLA target in seconds (`<= 1h`, D008/R014).
pub const DEFAULT_PURGE_TARGET_SECONDS: u32 = 3_600;

/// Rolling encrypted backup retention window in days (D004/D010).
pub const DEFAULT_BACKUP_RETENTION_DAYS: u32 = 14;

/// Default user-facing notice distinguishing saved-memory deletion from
/// independently retained conversation history and surfacing the 14-day
/// encrypted-backup retention exception (R014, R015, D004).
pub const DEFAULT_BACKUP_RETENTION_NOTICE: &str = "Encrypted backups roll off within 14 days and restore reconciles against the deletion journal so forgotten records cannot return. Saved-memory deletion does not delete independently retained conversation history.";

/// User-facing notice for expired temporary rooms (D005, R014, R015).
pub const TEMPORARY_ROOM_BACKUP_NOTICE: &str = "Temporary rooms are excluded from 14-day encrypted backups and purged within 1 hour of expiry; only a minimal content-free tombstone is retained.";

/// Genesis chain hash (`prev_hash` of `seq = 1`) in `privacy-journal.sqlite3`.
pub const GENESIS_PREV_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Additive durable SSE event type for tracked deletion progress.
pub const EVENT_DELETION_PROGRESSED: &str = "deletion.progressed";

/// Canonical ordered set of all 7 OpenAPI deletion surfaces.
pub const DELETION_SURFACES: [DeletionSurfaceKind; 7] = [
    DeletionSurfaceKind::PrimaryStore,
    DeletionSurfaceKind::Fts5Index,
    DeletionSurfaceKind::Embeddings,
    DeletionSurfaceKind::Summaries,
    DeletionSurfaceKind::Caches,
    DeletionSurfaceKind::DerivedArtifacts,
    DeletionSurfaceKind::ReplayPayloads,
];

const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 100;
const MAX_IDENTIFIER_LEN: usize = 128;
const EXPIRED_ROOM_TITLE_PLACEHOLDER: &str = "[expired]";
const EXPIRED_ROOM_POLICY_REASON: &str = "temporary_room_ttl_expired";

// ============================================================================
// Digest, path & timestamp helpers
// ============================================================================

/// Returns the default sibling `privacy-journal.sqlite3` path for `store_path`.
///
/// Placing the journal alongside `store.sqlite3` as an independent `0600`
/// SQLite file keeps it cleanly outside restorable backup archives (D010).
pub fn default_journal_path_for_store(store_path: &Path) -> PathBuf {
    match store_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(PRIVACY_JOURNAL_FILENAME),
        _ => PathBuf::from(PRIVACY_JOURNAL_FILENAME),
    }
}

/// Computes the canonical lowercase 64-character SHA-256 hex digest of a
/// resource or principal identifier (`memory_id`, `room_id`, `binding_id`,
/// `principal_id`, etc.), matching `deletion_jobs.target_id_digest`.
pub fn compute_resource_digest(id: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    encode_hex(&digest)
}

/// Computes the canonical lowercase 64-character SHA-256 hex digest of a
/// `(binding_id, grantee_id)` bot or room grant pair.
pub fn compute_grant_digest(binding_id: &str, grantee_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(binding_id.as_bytes());
    hasher.update(b":");
    hasher.update(grantee_id.as_bytes());
    encode_hex(&hasher.finalize())
}

fn encode_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

fn is_sha256_hex(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn is_prefixed_identifier(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if !(3..=MAX_IDENTIFIER_LEN).contains(&bytes.len()) || bytes.contains(&0) {
        return false;
    }
    let Some(pos) = raw.find('_') else {
        return false;
    };
    if pos == 0 || pos + 1 >= bytes.len() {
        return false;
    }
    let prefix = &bytes[..pos];
    let suffix = &bytes[pos + 1..];
    prefix[0].is_ascii_lowercase()
        && prefix[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && (suffix[0].is_ascii_lowercase() || suffix[0].is_ascii_digit())
        && suffix.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

fn validate_utc_timestamp(
    raw: &str,
    field: &'static str,
) -> Result<DateTime<Utc>, DeletionJournalError> {
    if !raw.ends_with('Z') {
        return Err(DeletionJournalError::Validation(DeletionValidationError {
            field,
            code: "invalid_timestamp",
            detail: "timestamp must be an RFC 3339 UTC string ending in Z",
        }));
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| {
            DeletionJournalError::Validation(DeletionValidationError {
                field,
                code: "invalid_timestamp",
                detail: "timestamp must be a valid RFC 3339 UTC value",
            })
        })
}

fn format_utc(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn checked_i64(value: u64, context: &'static str) -> Result<i64, DeletionJournalError> {
    i64::try_from(value).map_err(|_| DeletionJournalError::CorruptData(context))
}

fn non_neg_u64(value: i64, context: &'static str) -> Result<u64, DeletionJournalError> {
    u64::try_from(value).map_err(|_| DeletionJournalError::CorruptData(context))
}

// ============================================================================
// Errors
// ============================================================================

/// Structured field validation error for deletion journal & status APIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionValidationError {
    pub field: &'static str,
    pub code: &'static str,
    pub detail: &'static str,
}

/// Errors returned by [`PrivacyJournal`], [`DeletionCoordinator`] and [`PurgeWorker`].
#[derive(Debug)]
pub enum DeletionJournalError {
    Validation(DeletionValidationError),
    Unauthorized(Box<PolicyDenial>),
    NotFound,
    Conflict {
        code: PrivacyConflictCode,
        detail: &'static str,
    },
    IntegrityViolation(String),
    InsecurePermissions(String),
    TombstonedResurrectionBlocked {
        target_kind: JournalTargetKind,
        target_id_digest: String,
    },
    RevokedGrantResurrectionBlocked {
        target_kind: JournalTargetKind,
        target_id_digest: String,
    },
    PurgeSurfaceFailed {
        deletion_id: String,
        surface: DeletionSurfaceKind,
        detail: String,
    },
    MemoryStore(MemoryStoreError),
    Storage(sqlx::Error),
    Io(io::Error),
    CorruptData(&'static str),
}

impl fmt::Display for DeletionJournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(err) => {
                write!(f, "validation error on {}: {}", err.field, err.detail)
            }
            Self::Unauthorized(denial) => {
                write!(f, "unauthorized deletion operation: {:?}", denial.reason)
            }
            Self::NotFound => f.write_str("requested deletion target was not found"),
            Self::Conflict { code, detail } => {
                write!(f, "privacy conflict ({}): {detail}", code.as_str())
            }
            Self::IntegrityViolation(detail) => {
                write!(f, "privacy journal integrity violation: {detail}")
            }
            Self::InsecurePermissions(detail) => {
                write!(f, "privacy journal file permissions violation: {detail}")
            }
            Self::TombstonedResurrectionBlocked {
                target_kind,
                target_id_digest,
            } => write!(
                f,
                "resurrection of tombstoned {} ({}) is blocked by privacy journal",
                target_kind.as_str(),
                &target_id_digest[..12.min(target_id_digest.len())]
            ),
            Self::RevokedGrantResurrectionBlocked {
                target_kind,
                target_id_digest,
            } => write!(
                f,
                "resurrection of revoked {} ({}) is blocked by privacy journal",
                target_kind.as_str(),
                &target_id_digest[..12.min(target_id_digest.len())]
            ),
            Self::PurgeSurfaceFailed {
                deletion_id,
                surface,
                detail,
            } => write!(
                f,
                "purge failed on {deletion_id} surface {}: {detail}",
                surface.as_str()
            ),
            Self::MemoryStore(err) => write!(f, "memory store error: {err}"),
            Self::Storage(err) => write!(f, "deletion journal storage error: {err}"),
            Self::Io(err) => write!(f, "deletion journal I/O error: {err}"),
            Self::CorruptData(detail) => write!(f, "corrupt deletion state: {detail}"),
        }
    }
}

impl std::error::Error for DeletionJournalError {}

impl From<sqlx::Error> for DeletionJournalError {
    fn from(value: sqlx::Error) -> Self {
        Self::Storage(value)
    }
}

impl From<io::Error> for DeletionJournalError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<MemoryStoreError> for DeletionJournalError {
    fn from(value: MemoryStoreError) -> Self {
        match value {
            MemoryStoreError::Unauthorized(denial) => Self::Unauthorized(denial),
            MemoryStoreError::NotFound | MemoryStoreError::RoomNotFound => Self::NotFound,
            MemoryStoreError::Conflict { code, detail } => Self::Conflict { code, detail },
            MemoryStoreError::Validation(err) => Self::Validation(DeletionValidationError {
                field: err.field,
                code: err.code,
                detail: err.detail,
            }),
            other => Self::MemoryStore(other),
        }
    }
}

// ============================================================================
// Wire-compatible enums & structs matching contracts/openapi.yaml
// ============================================================================

/// Category of deleted or expired resource tracked in `deletion_jobs`
/// matching `contracts/openapi.yaml#/components/schemas/DeletionTargetKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletionTargetKind {
    SavedMemory,
    TemporaryRoom,
    ServiceBinding,
    DerivedArtifact,
}

impl DeletionTargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SavedMemory => "saved_memory",
            Self::TemporaryRoom => "temporary_room",
            Self::ServiceBinding => "service_binding",
            Self::DerivedArtifact => "derived_artifact",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DeletionJournalError> {
        match raw {
            "saved_memory" => Ok(Self::SavedMemory),
            "temporary_room" => Ok(Self::TemporaryRoom),
            "service_binding" => Ok(Self::ServiceBinding),
            "derived_artifact" => Ok(Self::DerivedArtifact),
            _ => Err(DeletionJournalError::Validation(DeletionValidationError {
                field: "target_kind",
                code: "invalid_enum",
                detail: "target_kind must be saved_memory, temporary_room, service_binding or derived_artifact",
            })),
        }
    }
}

/// Target category stored inside the independent content-free
/// `privacy-journal.sqlite3` (covers both deletion tombstones and revocation markers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalTargetKind {
    SavedMemory,
    TemporaryRoom,
    ServiceBinding,
    DerivedArtifact,
    BotGrant,
    RoomGrant,
}

impl JournalTargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SavedMemory => "saved_memory",
            Self::TemporaryRoom => "temporary_room",
            Self::ServiceBinding => "service_binding",
            Self::DerivedArtifact => "derived_artifact",
            Self::BotGrant => "bot_grant",
            Self::RoomGrant => "room_grant",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DeletionJournalError> {
        match raw {
            "saved_memory" => Ok(Self::SavedMemory),
            "temporary_room" => Ok(Self::TemporaryRoom),
            "service_binding" => Ok(Self::ServiceBinding),
            "derived_artifact" => Ok(Self::DerivedArtifact),
            "bot_grant" => Ok(Self::BotGrant),
            "room_grant" => Ok(Self::RoomGrant),
            _ => Err(DeletionJournalError::IntegrityViolation(format!(
                "unknown journal target_kind: {raw}"
            ))),
        }
    }
}

impl From<DeletionTargetKind> for JournalTargetKind {
    fn from(value: DeletionTargetKind) -> Self {
        match value {
            DeletionTargetKind::SavedMemory => Self::SavedMemory,
            DeletionTargetKind::TemporaryRoom => Self::TemporaryRoom,
            DeletionTargetKind::ServiceBinding => Self::ServiceBinding,
            DeletionTargetKind::DerivedArtifact => Self::DerivedArtifact,
        }
    }
}

/// Entry kind recorded in `privacy-journal.sqlite3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalEntryKind {
    DeletionTombstone,
    RevocationMarker,
}

impl JournalEntryKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeletionTombstone => "deletion_tombstone",
            Self::RevocationMarker => "revocation_marker",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DeletionJournalError> {
        match raw {
            "deletion_tombstone" => Ok(Self::DeletionTombstone),
            "revocation_marker" => Ok(Self::RevocationMarker),
            _ => Err(DeletionJournalError::IntegrityViolation(format!(
                "unknown journal entry_kind: {raw}"
            ))),
        }
    }
}

/// Strictly closed allowlist of content-free reason codes stored in
/// `privacy-journal.sqlite3` so user content can never enter the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalReasonCode {
    UserForgotten,
    TemporaryRoomExpired,
    RetentionExpired,
    ServiceRevoked,
    BotGrantRevoked,
    RoomGrantRevoked,
    DerivedArtifactPurged,
}

impl JournalReasonCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserForgotten => "user_forgotten",
            Self::TemporaryRoomExpired => "temporary_room_expired",
            Self::RetentionExpired => "retention_expired",
            Self::ServiceRevoked => "service_revoked",
            Self::BotGrantRevoked => "bot_grant_revoked",
            Self::RoomGrantRevoked => "room_grant_revoked",
            Self::DerivedArtifactPurged => "derived_artifact_purged",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DeletionJournalError> {
        match raw {
            "user_forgotten" => Ok(Self::UserForgotten),
            "temporary_room_expired" => Ok(Self::TemporaryRoomExpired),
            "retention_expired" => Ok(Self::RetentionExpired),
            "service_revoked" => Ok(Self::ServiceRevoked),
            "bot_grant_revoked" => Ok(Self::BotGrantRevoked),
            "room_grant_revoked" => Ok(Self::RoomGrantRevoked),
            "derived_artifact_purged" => Ok(Self::DerivedArtifactPurged),
            _ => Err(DeletionJournalError::IntegrityViolation(format!(
                "unknown journal reason_code: {raw}"
            ))),
        }
    }
}

/// Overall status of a tracked deletion job matching `DeletionJobStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletionJobStatus {
    Queued,
    InProgress,
    Completed,
    Failed,
}

impl DeletionJobStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DeletionJournalError> {
        match raw {
            "queued" => Ok(Self::Queued),
            "in_progress" => Ok(Self::InProgress),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            _ => Err(DeletionJournalError::Validation(DeletionValidationError {
                field: "status",
                code: "invalid_enum",
                detail: "status must be queued, in_progress, completed or failed",
            })),
        }
    }
}

/// Storage or derivative surface covered by tracked deletion purge matching
/// `DeletionSurfaceKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletionSurfaceKind {
    PrimaryStore,
    Fts5Index,
    Embeddings,
    Summaries,
    Caches,
    DerivedArtifacts,
    ReplayPayloads,
}

impl DeletionSurfaceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrimaryStore => "primary_store",
            Self::Fts5Index => "fts5_index",
            Self::Embeddings => "embeddings",
            Self::Summaries => "summaries",
            Self::Caches => "caches",
            Self::DerivedArtifacts => "derived_artifacts",
            Self::ReplayPayloads => "replay_payloads",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DeletionJournalError> {
        match raw {
            "primary_store" => Ok(Self::PrimaryStore),
            "fts5_index" => Ok(Self::Fts5Index),
            "embeddings" => Ok(Self::Embeddings),
            "summaries" => Ok(Self::Summaries),
            "caches" => Ok(Self::Caches),
            "derived_artifacts" => Ok(Self::DerivedArtifacts),
            "replay_payloads" => Ok(Self::ReplayPayloads),
            _ => Err(DeletionJournalError::CorruptData(
                "unknown deletion surface",
            )),
        }
    }
}

/// Per-surface purge completion state matching `DeletionSurfaceStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletionSurfaceStatus {
    Pending,
    Purged,
    NotApplicable,
    Failed,
}

impl DeletionSurfaceStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Purged => "purged",
            Self::NotApplicable => "not_applicable",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DeletionJournalError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "purged" => Ok(Self::Purged),
            "not_applicable" => Ok(Self::NotApplicable),
            "failed" => Ok(Self::Failed),
            _ => Err(DeletionJournalError::CorruptData(
                "unknown deletion surface status",
            )),
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Purged | Self::NotApplicable)
    }
}

/// Wire-compatible tracked deletion status record matching
/// `contracts/openapi.yaml#/components/schemas/DeletionStatusRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletionStatusRecord {
    pub deletion_id: String,
    pub owner_principal_id: String,
    pub target_kind: DeletionTargetKind,
    pub target_id_digest: String,
    pub status: DeletionJobStatus,
    pub immediately_unavailable: bool,
    pub conversation_history_unaffected: bool,
    pub surfaces: Vec<DeletionSurfaceProgressRecord>,
    pub purge_target_seconds: u32,
    pub backup_retention_days: u32,
    pub backup_retention_notice: String,
    pub revision: u64,
    pub requested_at: String,
    pub completed_at: Option<String>,
}

/// Wire-compatible paginated list matching
/// `contracts/openapi.yaml#/components/schemas/DeletionStatusList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletionStatusListRecord {
    pub principal_id: String,
    pub items: Vec<DeletionStatusRecord>,
    pub outstanding_count: u64,
    pub completed_count: u64,
    pub backup_retention_days: u32,
    pub backup_retention_notice: String,
    pub next_cursor: Option<String>,
    pub total: u64,
}

/// Query filter for `GET /api/v1/me/deletions`.
#[derive(Debug, Clone, Default)]
pub struct ListDeletionsFilter {
    pub status: Option<DeletionJobStatus>,
    pub target_kind: Option<DeletionTargetKind>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

/// One content-free integrity-chained entry stored in `privacy-journal.sqlite3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub seq: u64,
    pub entry_id: String,
    pub entry_kind: JournalEntryKind,
    pub target_kind: JournalTargetKind,
    pub target_id_digest: String,
    pub owner_principal_digest: String,
    pub deletion_id: Option<String>,
    pub policy_version: u64,
    pub revocation_epoch: u64,
    pub reason_code: JournalReasonCode,
    pub recorded_at: String,
    pub prev_hash: String,
    pub entry_hash: String,
}

/// Result of verifying the hash chain and file permissions of `privacy-journal.sqlite3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalIntegrityReport {
    pub entry_count: u64,
    pub head_seq: u64,
    pub head_hash: String,
}

/// Input parameters for appending a content-free entry to [`PrivacyJournal`].
#[derive(Debug, Clone)]
pub struct AppendJournalEntryRequest {
    pub target_kind: JournalTargetKind,
    pub target_id_digest: String,
    pub owner_principal_digest: String,
    pub deletion_id: Option<String>,
    pub policy_version: u64,
    pub revocation_epoch: u64,
    pub reason_code: JournalReasonCode,
    pub recorded_at: String,
}

// ============================================================================
// Independent PrivacyJournal (`privacy-journal.sqlite3`, mode `0600`)
// ============================================================================

const JOURNAL_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS journal_meta (
    key TEXT NOT NULL PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS journal_entries (
    seq INTEGER PRIMARY KEY,
    entry_id TEXT NOT NULL UNIQUE
        CHECK (
            length(entry_id) BETWEEN 3 AND 128
            AND instr(entry_id, char(0)) = 0
            AND entry_id GLOB 'jrn_[a-z0-9]*'
            AND substr(entry_id, 5) NOT GLOB '*[^a-z0-9._-]*'
        ),
    entry_kind TEXT NOT NULL
        CHECK (entry_kind IN ('deletion_tombstone', 'revocation_marker')),
    target_kind TEXT NOT NULL
        CHECK (target_kind IN (
            'saved_memory',
            'temporary_room',
            'service_binding',
            'derived_artifact',
            'bot_grant',
            'room_grant'
        )),
    target_id_digest TEXT NOT NULL
        CHECK (
            length(target_id_digest) = 64
            AND target_id_digest NOT GLOB '*[^0-9a-f]*'
        ),
    owner_principal_digest TEXT NOT NULL
        CHECK (
            length(owner_principal_digest) = 64
            AND owner_principal_digest NOT GLOB '*[^0-9a-f]*'
        ),
    deletion_id TEXT
        CHECK (
            deletion_id IS NULL
            OR (
                length(deletion_id) BETWEEN 3 AND 128
                AND instr(deletion_id, char(0)) = 0
                AND instr(deletion_id, '_') > 1
                AND deletion_id GLOB '[a-z]*'
                AND deletion_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    policy_version INTEGER NOT NULL DEFAULT 1
        CHECK (policy_version >= 1),
    revocation_epoch INTEGER NOT NULL DEFAULT 0
        CHECK (revocation_epoch >= 0),
    reason_code TEXT NOT NULL
        CHECK (reason_code IN (
            'user_forgotten',
            'temporary_room_expired',
            'retention_expired',
            'service_revoked',
            'bot_grant_revoked',
            'room_grant_revoked',
            'derived_artifact_purged'
        )),
    recorded_at TEXT NOT NULL
        CHECK (
            length(recorded_at) >= 20
            AND substr(recorded_at, 5, 1) = '-'
            AND substr(recorded_at, 8, 1) = '-'
            AND substr(recorded_at, 11, 1) = 'T'
            AND substr(recorded_at, 14, 1) = ':'
            AND substr(recorded_at, 17, 1) = ':'
            AND substr(recorded_at, -1, 1) = 'Z'
        ),
    prev_hash TEXT NOT NULL
        CHECK (
            length(prev_hash) = 64
            AND prev_hash NOT GLOB '*[^0-9a-f]*'
        ),
    entry_hash TEXT NOT NULL UNIQUE
        CHECK (
            length(entry_hash) = 64
            AND entry_hash NOT GLOB '*[^0-9a-f]*'
        )
);

CREATE INDEX IF NOT EXISTS journal_entries_kind_digest_idx
ON journal_entries(entry_kind, target_kind, target_id_digest);

CREATE INDEX IF NOT EXISTS journal_entries_deletion_id_idx
ON journal_entries(deletion_id)
WHERE deletion_id IS NOT NULL;

CREATE TRIGGER IF NOT EXISTS journal_entries_append_only_update
BEFORE UPDATE ON journal_entries
BEGIN
    SELECT RAISE(ABORT, 'privacy journal entries are append-only and cannot be modified');
END;

CREATE TRIGGER IF NOT EXISTS journal_entries_append_only_delete
BEFORE DELETE ON journal_entries
BEGIN
    SELECT RAISE(ABORT, 'privacy journal entries are append-only and cannot be deleted');
END;

CREATE TRIGGER IF NOT EXISTS journal_entries_no_replace_insert
BEFORE INSERT ON journal_entries
WHEN EXISTS (
    SELECT 1 FROM journal_entries
    WHERE seq = NEW.seq OR entry_id = NEW.entry_id OR entry_hash = NEW.entry_hash
)
BEGIN
    SELECT RAISE(ABORT, 'privacy journal entries cannot be overwritten');
END;
"#;

/// Handle to the independent, content-free, integrity-chained
/// `privacy-journal.sqlite3` database (Unix mode `0600`).
#[derive(Debug, Clone)]
pub struct PrivacyJournal {
    path: PathBuf,
    pool: SqlitePool,
}

impl PrivacyJournal {
    /// Opens or creates an independent `privacy-journal.sqlite3` file at `path`,
    /// enforcing non-symlink / single-link / `0600` permissions, installing
    /// append-only schema triggers, and verifying the integrity hash chain
    /// before returning (fail closed on tampering or insecure permissions).
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, DeletionJournalError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
                }
            }
        }

        validate_journal_sidecar(&path, "-wal")?;
        validate_journal_sidecar(&path, "-shm")?;
        let file = open_private_journal_file(&path)?;
        drop(file);

        let connect = SqliteConnectOptions::new()
            .filename(&path)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(connect)
            .await?;

        let init_result = initialize_journal_schema(&pool).await;
        if let Err(err) = init_result {
            pool.close().await;
            return Err(err);
        }

        tighten_journal_sidecar_permissions(&path, "-wal")?;
        tighten_journal_sidecar_permissions(&path, "-shm")?;

        let journal = Self { path, pool };
        if let Err(err) = journal.verify_integrity().await {
            journal.pool.close().await;
            return Err(err);
        }
        Ok(journal)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Verifies on-disk `0600` private permissions, append-only schema presence,
    /// contiguous `seq` numbering, genesis linkage and every SHA-256 chain hash.
    pub async fn verify_integrity(&self) -> Result<JournalIntegrityReport, DeletionJournalError> {
        verify_journal_file_permissions(&self.path)?;
        validate_journal_sidecar(&self.path, "-wal")?;
        validate_journal_sidecar(&self.path, "-shm")?;

        let format_value: Option<String> =
            sqlx::query_scalar("SELECT value FROM journal_meta WHERE key = 'journal_format'")
                .fetch_optional(&self.pool)
                .await?;
        if format_value.as_deref() != Some(PRIVACY_JOURNAL_FORMAT) {
            return Err(DeletionJournalError::IntegrityViolation(
                "privacy journal format metadata missing or tampered".to_owned(),
            ));
        }

        let entries = self.list_entries().await?;
        let mut expected_seq: u64 = 1;
        let mut expected_prev_hash = GENESIS_PREV_HASH.to_owned();

        for entry in &entries {
            if entry.seq != expected_seq {
                return Err(DeletionJournalError::IntegrityViolation(format!(
                    "non-contiguous journal sequence: expected {expected_seq}, got {}",
                    entry.seq
                )));
            }
            if entry.prev_hash != expected_prev_hash {
                return Err(DeletionJournalError::IntegrityViolation(format!(
                    "broken chain linkage at seq {}",
                    entry.seq
                )));
            }
            if !is_sha256_hex(&entry.target_id_digest)
                || !is_sha256_hex(&entry.owner_principal_digest)
                || !is_sha256_hex(&entry.prev_hash)
                || !is_sha256_hex(&entry.entry_hash)
            {
                return Err(DeletionJournalError::IntegrityViolation(format!(
                    "invalid digest hex at seq {}",
                    entry.seq
                )));
            }
            let recomputed = compute_chain_entry_hash(
                entry.seq,
                &entry.entry_id,
                entry.entry_kind,
                entry.target_kind,
                &entry.target_id_digest,
                &entry.owner_principal_digest,
                entry.deletion_id.as_deref(),
                entry.policy_version,
                entry.revocation_epoch,
                entry.reason_code,
                &entry.recorded_at,
                &entry.prev_hash,
            );
            if entry.entry_hash != recomputed {
                return Err(DeletionJournalError::IntegrityViolation(format!(
                    "entry hash mismatch at seq {}",
                    entry.seq
                )));
            }
            expected_prev_hash = entry.entry_hash.clone();
            expected_seq = expected_seq
                .checked_add(1)
                .ok_or(DeletionJournalError::CorruptData("journal seq overflow"))?;
        }

        Ok(JournalIntegrityReport {
            entry_count: entries.len() as u64,
            head_seq: expected_seq - 1,
            head_hash: expected_prev_hash,
        })
    }

    /// Appends a content-free integrity-chained deletion tombstone.
    pub async fn append_tombstone(
        &self,
        req: AppendJournalEntryRequest,
    ) -> Result<JournalEntry, DeletionJournalError> {
        self.append_entry(JournalEntryKind::DeletionTombstone, req)
            .await
    }

    /// Appends a content-free integrity-chained revocation marker.
    pub async fn append_revocation(
        &self,
        req: AppendJournalEntryRequest,
    ) -> Result<JournalEntry, DeletionJournalError> {
        self.append_entry(JournalEntryKind::RevocationMarker, req)
            .await
    }

    async fn append_entry(
        &self,
        entry_kind: JournalEntryKind,
        req: AppendJournalEntryRequest,
    ) -> Result<JournalEntry, DeletionJournalError> {
        verify_journal_file_permissions(&self.path)?;
        if !is_sha256_hex(&req.target_id_digest) {
            return Err(DeletionJournalError::Validation(DeletionValidationError {
                field: "target_id_digest",
                code: "invalid_digest",
                detail: "target_id_digest must be a 64-character lowercase SHA-256 hex digest",
            }));
        }
        if !is_sha256_hex(&req.owner_principal_digest) {
            return Err(DeletionJournalError::Validation(DeletionValidationError {
                field: "owner_principal_digest",
                code: "invalid_digest",
                detail: "owner_principal_digest must be a 64-character lowercase SHA-256 hex digest",
            }));
        }
        if let Some(ref del_id) = req.deletion_id {
            if !is_prefixed_identifier(del_id) {
                return Err(DeletionJournalError::Validation(DeletionValidationError {
                    field: "deletion_id",
                    code: "invalid_identifier",
                    detail: "deletion_id must be a valid prefixed contract identifier",
                }));
            }
        }
        if req.policy_version == 0 {
            return Err(DeletionJournalError::Validation(DeletionValidationError {
                field: "policy_version",
                code: "out_of_range",
                detail: "policy_version must be at least 1",
            }));
        }
        let recorded_dt = validate_utc_timestamp(&req.recorded_at, "recorded_at")?;
        let recorded_iso = format_utc(recorded_dt);

        let mut tx = begin_immediate(&self.pool).await?;

        let last_row =
            sqlx::query("SELECT seq, entry_hash FROM journal_entries ORDER BY seq DESC LIMIT 1")
                .fetch_optional(&mut *tx)
                .await?;

        let (next_seq, prev_hash) = match last_row {
            Some(row) => {
                let seq = non_neg_u64(row.try_get::<i64, _>("seq")?, "invalid journal seq")?;
                let prev: String = row.try_get("entry_hash")?;
                (
                    seq.checked_add(1)
                        .ok_or(DeletionJournalError::CorruptData("journal seq overflow"))?,
                    prev,
                )
            }
            None => (1_u64, GENESIS_PREV_HASH.to_owned()),
        };

        let entry_id = derive_journal_entry_id(
            next_seq,
            entry_kind,
            req.target_kind,
            &req.target_id_digest,
            &prev_hash,
        );
        let entry_hash = compute_chain_entry_hash(
            next_seq,
            &entry_id,
            entry_kind,
            req.target_kind,
            &req.target_id_digest,
            &req.owner_principal_digest,
            req.deletion_id.as_deref(),
            req.policy_version,
            req.revocation_epoch,
            req.reason_code,
            &recorded_iso,
            &prev_hash,
        );

        sqlx::query(
            "INSERT INTO journal_entries (
                 seq, entry_id, entry_kind, target_kind, target_id_digest,
                 owner_principal_digest, deletion_id, policy_version,
                 revocation_epoch, reason_code, recorded_at, prev_hash, entry_hash
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(checked_i64(next_seq, "journal seq overflow")?)
        .bind(&entry_id)
        .bind(entry_kind.as_str())
        .bind(req.target_kind.as_str())
        .bind(&req.target_id_digest)
        .bind(&req.owner_principal_digest)
        .bind(req.deletion_id.as_deref())
        .bind(checked_i64(req.policy_version, "policy_version overflow")?)
        .bind(checked_i64(
            req.revocation_epoch,
            "revocation_epoch overflow",
        )?)
        .bind(req.reason_code.as_str())
        .bind(&recorded_iso)
        .bind(&prev_hash)
        .bind(&entry_hash)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        tighten_journal_sidecar_permissions(&self.path, "-wal")?;
        tighten_journal_sidecar_permissions(&self.path, "-shm")?;

        Ok(JournalEntry {
            seq: next_seq,
            entry_id,
            entry_kind,
            target_kind: req.target_kind,
            target_id_digest: req.target_id_digest,
            owner_principal_digest: req.owner_principal_digest,
            deletion_id: req.deletion_id,
            policy_version: req.policy_version,
            revocation_epoch: req.revocation_epoch,
            reason_code: req.reason_code,
            recorded_at: recorded_iso,
            prev_hash,
            entry_hash,
        })
    }

    /// Returns true if a deletion tombstone exists for `(target_kind, sha256(target_id))`.
    pub async fn is_tombstoned(
        &self,
        target_kind: JournalTargetKind,
        target_id: &str,
    ) -> Result<bool, DeletionJournalError> {
        let digest = compute_resource_digest(target_id);
        self.is_digest_tombstoned(target_kind, &digest).await
    }

    /// Returns true if a deletion tombstone exists for `(target_kind, target_id_digest)`.
    pub async fn is_digest_tombstoned(
        &self,
        target_kind: JournalTargetKind,
        target_id_digest: &str,
    ) -> Result<bool, DeletionJournalError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM journal_entries
             WHERE entry_kind = 'deletion_tombstone'
               AND target_kind = ?
               AND target_id_digest = ?",
        )
        .bind(target_kind.as_str())
        .bind(target_id_digest)
        .fetch_one(&self.pool)
        .await?;
        Ok(count > 0)
    }

    /// Returns true if a revocation marker exists for `(target_kind, sha256(target_id))`.
    pub async fn is_revoked(
        &self,
        target_kind: JournalTargetKind,
        target_id: &str,
    ) -> Result<bool, DeletionJournalError> {
        let digest = compute_resource_digest(target_id);
        self.is_digest_revoked(target_kind, &digest).await
    }

    /// Returns true if a revocation marker exists for `(target_kind, target_id_digest)`.
    pub async fn is_digest_revoked(
        &self,
        target_kind: JournalTargetKind,
        target_id_digest: &str,
    ) -> Result<bool, DeletionJournalError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM journal_entries
             WHERE entry_kind = 'revocation_marker'
               AND target_kind = ?
               AND target_id_digest = ?",
        )
        .bind(target_kind.as_str())
        .bind(target_id_digest)
        .fetch_one(&self.pool)
        .await?;
        Ok(count > 0)
    }

    /// Fails closed if `target_id` has a deletion tombstone in this journal.
    pub async fn assert_not_tombstoned(
        &self,
        target_kind: JournalTargetKind,
        target_id: &str,
    ) -> Result<(), DeletionJournalError> {
        let digest = compute_resource_digest(target_id);
        if self.is_digest_tombstoned(target_kind, &digest).await? {
            return Err(DeletionJournalError::TombstonedResurrectionBlocked {
                target_kind,
                target_id_digest: digest,
            });
        }
        Ok(())
    }

    /// Fails closed if `target_id` (or grant digest) has a revocation marker in this journal.
    pub async fn assert_not_revoked(
        &self,
        target_kind: JournalTargetKind,
        target_id_digest: &str,
    ) -> Result<(), DeletionJournalError> {
        if self
            .is_digest_revoked(target_kind, target_id_digest)
            .await?
        {
            return Err(DeletionJournalError::RevokedGrantResurrectionBlocked {
                target_kind,
                target_id_digest: target_id_digest.to_owned(),
            });
        }
        Ok(())
    }

    /// Returns the full set of tombstoned `(target_kind, target_id_digest)` pairs.
    pub async fn all_tombstoned_digests(
        &self,
    ) -> Result<HashSet<(JournalTargetKind, String)>, DeletionJournalError> {
        let rows = sqlx::query(
            "SELECT target_kind, target_id_digest
             FROM journal_entries
             WHERE entry_kind = 'deletion_tombstone'",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = HashSet::with_capacity(rows.len());
        for row in rows {
            let kind_str: String = row.try_get("target_kind")?;
            let digest: String = row.try_get("target_id_digest")?;
            out.insert((JournalTargetKind::parse(&kind_str)?, digest));
        }
        Ok(out)
    }

    /// Returns the full set of revoked `(target_kind, target_id_digest)` pairs.
    pub async fn all_revoked_digests(
        &self,
    ) -> Result<HashSet<(JournalTargetKind, String)>, DeletionJournalError> {
        let rows = sqlx::query(
            "SELECT target_kind, target_id_digest
             FROM journal_entries
             WHERE entry_kind = 'revocation_marker'",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = HashSet::with_capacity(rows.len());
        for row in rows {
            let kind_str: String = row.try_get("target_kind")?;
            let digest: String = row.try_get("target_id_digest")?;
            out.insert((JournalTargetKind::parse(&kind_str)?, digest));
        }
        Ok(out)
    }

    /// Lists all entries ordered strictly by `seq ASC`.
    pub async fn list_entries(&self) -> Result<Vec<JournalEntry>, DeletionJournalError> {
        let rows = sqlx::query(
            "SELECT seq, entry_id, entry_kind, target_kind, target_id_digest,
                    owner_principal_digest, deletion_id, policy_version,
                    revocation_epoch, reason_code, recorded_at, prev_hash, entry_hash
             FROM journal_entries
             ORDER BY seq ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let seq = non_neg_u64(row.try_get::<i64, _>("seq")?, "invalid journal seq")?;
            let entry_id: String = row.try_get("entry_id")?;
            let entry_kind = JournalEntryKind::parse(&row.try_get::<String, _>("entry_kind")?)?;
            let target_kind = JournalTargetKind::parse(&row.try_get::<String, _>("target_kind")?)?;
            let target_id_digest: String = row.try_get("target_id_digest")?;
            let owner_principal_digest: String = row.try_get("owner_principal_digest")?;
            let deletion_id: Option<String> = row.try_get("deletion_id")?;
            let policy_version = non_neg_u64(
                row.try_get::<i64, _>("policy_version")?,
                "invalid journal policy_version",
            )?;
            let revocation_epoch = non_neg_u64(
                row.try_get::<i64, _>("revocation_epoch")?,
                "invalid journal revocation_epoch",
            )?;
            let reason_code = JournalReasonCode::parse(&row.try_get::<String, _>("reason_code")?)?;
            let recorded_at: String = row.try_get("recorded_at")?;
            let prev_hash: String = row.try_get("prev_hash")?;
            let entry_hash: String = row.try_get("entry_hash")?;

            out.push(JournalEntry {
                seq,
                entry_id,
                entry_kind,
                target_kind,
                target_id_digest,
                owner_principal_digest,
                deletion_id,
                policy_version,
                revocation_epoch,
                reason_code,
                recorded_at,
                prev_hash,
                entry_hash,
            });
        }
        Ok(out)
    }

    async fn find_entry_by_deletion_id(
        &self,
        deletion_id: &str,
        target_id_digest: &str,
    ) -> Result<Option<JournalEntry>, DeletionJournalError> {
        let row = sqlx::query(
            "SELECT seq, entry_id, entry_kind, target_kind, target_id_digest,
                    owner_principal_digest, deletion_id, policy_version,
                    revocation_epoch, reason_code, recorded_at, prev_hash, entry_hash
             FROM journal_entries
             WHERE deletion_id = ? AND target_id_digest = ?
             ORDER BY seq ASC
             LIMIT 1",
        )
        .bind(deletion_id)
        .bind(target_id_digest)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(JournalEntry {
            seq: non_neg_u64(row.try_get::<i64, _>("seq")?, "invalid journal seq")?,
            entry_id: row.try_get("entry_id")?,
            entry_kind: JournalEntryKind::parse(&row.try_get::<String, _>("entry_kind")?)?,
            target_kind: JournalTargetKind::parse(&row.try_get::<String, _>("target_kind")?)?,
            target_id_digest: row.try_get("target_id_digest")?,
            owner_principal_digest: row.try_get("owner_principal_digest")?,
            deletion_id: row.try_get("deletion_id")?,
            policy_version: non_neg_u64(
                row.try_get::<i64, _>("policy_version")?,
                "invalid journal policy_version",
            )?,
            revocation_epoch: non_neg_u64(
                row.try_get::<i64, _>("revocation_epoch")?,
                "invalid journal revocation_epoch",
            )?,
            reason_code: JournalReasonCode::parse(&row.try_get::<String, _>("reason_code")?)?,
            recorded_at: row.try_get("recorded_at")?,
            prev_hash: row.try_get("prev_hash")?,
            entry_hash: row.try_get("entry_hash")?,
        }))
    }
}

async fn initialize_journal_schema(pool: &SqlitePool) -> Result<(), DeletionJournalError> {
    sqlx::raw_sql(JOURNAL_SCHEMA_SQL).execute(pool).await?;
    sqlx::query("INSERT OR IGNORE INTO journal_meta (key, value) VALUES ('journal_format', ?)")
        .bind(PRIVACY_JOURNAL_FORMAT)
        .execute(pool)
        .await?;
    sqlx::query("INSERT OR IGNORE INTO journal_meta (key, value) VALUES ('schema_version', ?)")
        .bind(PRIVACY_JOURNAL_SCHEMA_VERSION.to_string())
        .execute(pool)
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn compute_chain_entry_hash(
    seq: u64,
    entry_id: &str,
    entry_kind: JournalEntryKind,
    target_kind: JournalTargetKind,
    target_id_digest: &str,
    owner_principal_digest: &str,
    deletion_id: Option<&str>,
    policy_version: u64,
    revocation_epoch: u64,
    reason_code: JournalReasonCode,
    recorded_at: &str,
    prev_hash: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:privacy-journal:v1\0");
    hasher.update(seq.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(entry_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(entry_kind.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(target_kind.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(target_id_digest.as_bytes());
    hasher.update(b"\0");
    hasher.update(owner_principal_digest.as_bytes());
    hasher.update(b"\0");
    hasher.update(deletion_id.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(policy_version.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(revocation_epoch.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(reason_code.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(recorded_at.as_bytes());
    hasher.update(b"\0");
    hasher.update(prev_hash.as_bytes());
    encode_hex(&hasher.finalize())
}

fn derive_journal_entry_id(
    seq: u64,
    entry_kind: JournalEntryKind,
    target_kind: JournalTargetKind,
    target_id_digest: &str,
    prev_hash: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:privacy-journal-id:v1\0");
    hasher.update(seq.to_be_bytes());
    hasher.update(entry_kind.as_str().as_bytes());
    hasher.update(target_kind.as_str().as_bytes());
    hasher.update(target_id_digest.as_bytes());
    hasher.update(prev_hash.as_bytes());
    let digest = encode_hex(&hasher.finalize());
    format!("jrn_{}", &digest[..24])
}

fn open_private_journal_file(path: &Path) -> Result<File, DeletionJournalError> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(DeletionJournalError::InsecurePermissions(
                "privacy journal path must not be a symlink".to_owned(),
            ));
        }
        if !meta.is_file() {
            return Err(DeletionJournalError::InsecurePermissions(
                "privacy journal path must be a regular file".to_owned(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if meta.nlink() != 1 {
                return Err(DeletionJournalError::InsecurePermissions(
                    "privacy journal must have exactly one hard link".to_owned(),
                ));
            }
            let mode = meta.permissions().mode() & 0o777;
            if mode != 0o600 {
                return Err(DeletionJournalError::InsecurePermissions(format!(
                    "privacy journal mode {:04o} violates required 0600",
                    mode
                )));
            }
        }
    }

    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(path).map_err(|err| {
        if err.raw_os_error() == Some(libc::ELOOP) {
            DeletionJournalError::InsecurePermissions(
                "privacy journal path must not be a symlink".to_owned(),
            )
        } else {
            DeletionJournalError::Io(err)
        }
    })?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(DeletionJournalError::InsecurePermissions(
            "privacy journal path must be a regular file".to_owned(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.nlink() != 1 {
            return Err(DeletionJournalError::InsecurePermissions(
                "privacy journal must have exactly one hard link".to_owned(),
            ));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn verify_journal_file_permissions(path: &Path) -> Result<(), DeletionJournalError> {
    let meta = std::fs::symlink_metadata(path).map_err(|err| {
        DeletionJournalError::InsecurePermissions(format!(
            "privacy journal missing or unreadable: {err}"
        ))
    })?;
    if meta.file_type().is_symlink() {
        return Err(DeletionJournalError::InsecurePermissions(
            "privacy journal must not be a symlink".to_owned(),
        ));
    }
    if !meta.is_file() {
        return Err(DeletionJournalError::InsecurePermissions(
            "privacy journal must be a regular file".to_owned(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.nlink() != 1 {
            return Err(DeletionJournalError::InsecurePermissions(
                "privacy journal must not have multiple hard links".to_owned(),
            ));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(DeletionJournalError::InsecurePermissions(format!(
                "privacy journal mode {:04o} does not match required 0600",
                mode
            )));
        }
    }
    Ok(())
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn validate_journal_sidecar(path: &Path, suffix: &str) -> Result<(), DeletionJournalError> {
    let sc = sidecar_path(path, suffix);
    match std::fs::symlink_metadata(&sc) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(DeletionJournalError::Io(err)),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(DeletionJournalError::InsecurePermissions(format!(
                    "privacy journal sidecar {suffix} must not be a symlink"
                )));
            }
            if !meta.is_file() {
                return Err(DeletionJournalError::InsecurePermissions(format!(
                    "privacy journal sidecar {suffix} must be a regular file"
                )));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() != 1 {
                    return Err(DeletionJournalError::InsecurePermissions(format!(
                        "privacy journal sidecar {suffix} must have exactly one hard link"
                    )));
                }
            }
            Ok(())
        }
    }
}

fn tighten_journal_sidecar_permissions(
    path: &Path,
    suffix: &str,
) -> Result<(), DeletionJournalError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let sc = sidecar_path(path, suffix);
        if let Ok(meta) = std::fs::symlink_metadata(&sc) {
            if !meta.file_type().is_symlink() && meta.is_file() {
                std::fs::set_permissions(&sc, std::fs::Permissions::from_mode(0o600))?;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, suffix);
    }
    Ok(())
}

// ============================================================================
// Surface purge hooks (extensible for embeddings, caches, summaries, tests)
// ============================================================================

/// Execution context passed to an optional [`SurfacePurgeHook`].
#[derive(Debug, Clone)]
pub struct SurfacePurgeContext {
    pub deletion_id: String,
    pub target_kind: DeletionTargetKind,
    pub target_id_digest: String,
    pub owner_principal_id: String,
    pub surface: DeletionSurfaceKind,
    pub dependency_refs: Vec<String>,
    pub now: String,
}

/// Outcome returned by a [`SurfacePurgeHook`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfacePurgeOutcome {
    Purged,
    NotApplicable,
}

/// Hook allowing external/optional surfaces (embeddings, caches, summaries,
/// derived artifacts, replay payloads) or fault-injection tests to participate
/// in resumable [`PurgeWorker`] execution.
pub trait SurfacePurgeHook: Send + Sync {
    fn purge_surface(&self, ctx: &SurfacePurgeContext) -> Result<SurfacePurgeOutcome, String>;
}

// ============================================================================
// Outcomes & reports
// ============================================================================

/// Combined outcome of forgetting a memory and appending its content-free
/// tombstone to `privacy-journal.sqlite3`.
#[derive(Debug, Clone)]
pub struct ForgetMemoryJournalOutcome {
    pub forget: MemoryForgetOutcome,
    pub journal_entry: JournalEntry,
}

/// Outcome of expiring a temporary room and queuing tracked cross-surface purge.
#[derive(Debug, Clone)]
pub struct TemporaryRoomDeletionOutcome {
    pub room_id: String,
    pub deletion_id: String,
    pub target_id_digest: String,
    pub journal_entry: JournalEntry,
    pub deletion_record: DeletionStatusRecord,
}

/// Outcome of expiring a memory whose `expires_at` deadline has passed.
#[derive(Debug, Clone)]
pub struct MemoryRetentionExpiryOutcome {
    pub memory_id: String,
    pub deletion_id: String,
    pub target_id_digest: String,
    pub journal_entry: JournalEntry,
}

/// Report for a single deletion job processed by [`PurgeWorker`].
#[derive(Debug, Clone)]
pub struct PurgeJobReport {
    pub deletion_id: String,
    pub target_kind: DeletionTargetKind,
    pub target_id_digest: String,
    pub status: DeletionJobStatus,
    pub surfaces_processed_this_run: Vec<DeletionSurfaceKind>,
    pub completed: bool,
    pub within_purge_sla: bool,
    pub elapsed_seconds: Option<u64>,
    pub progressed_event: Option<PrivacyDurableEvent>,
    pub failure_detail: Option<String>,
}

/// Aggregate report from one resumable [`PurgeWorker::run_once`] pass.
#[derive(Debug, Clone, Default)]
pub struct PurgeBatchReport {
    pub jobs: Vec<PurgeJobReport>,
    pub completed_jobs: u64,
    pub failed_jobs: u64,
    pub remaining_jobs: u64,
}

/// Report from reconciling `store.sqlite3` against `privacy-journal.sqlite3`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconciliationReport {
    pub journal_entries_checked: u64,
    pub memories_scrubbed: u64,
    pub temporary_rooms_purged: u64,
    pub service_bindings_revoked: u64,
    pub bot_grants_revoked: u64,
    pub room_grants_revoked: u64,
    pub disclosures_invalidated: u64,
    pub brief_citations_redacted: u64,
}

/// Report from safe FTS5 reindexing guarded by `privacy-journal.sqlite3`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReindexReport {
    pub indexed_rows: u64,
    pub blocked_tombstoned_rows: u64,
}

// ============================================================================
// DeletionCoordinator
// ============================================================================

/// Coordinates immediate forgetting, temporary-room & retention expiry,
/// content-free journal tombstoning, `GET /api/v1/me/deletions` status
/// reporting, and anti-resurrection reconciliation.
#[derive(Debug, Clone)]
pub struct DeletionCoordinator {
    pool: SqlitePool,
    journal: PrivacyJournal,
    mode: PolicyMode,
    policy: PolicyService,
    document_vault_root: Option<std::path::PathBuf>,
}

impl DeletionCoordinator {
    pub fn new(pool: SqlitePool, journal: PrivacyJournal, mode: PolicyMode) -> Self {
        Self {
            pool,
            journal,
            mode,
            policy: PolicyService::new(mode),
            document_vault_root: None,
        }
    }

    /// Configure the local document vault root so anti-resurrection room purges
    /// unlink zero-refcount SHA-256 blobs post-commit.
    pub fn with_document_vault_root(mut self, root_dir: std::path::PathBuf) -> Self {
        self.document_vault_root = Some(root_dir);
        self
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn journal(&self) -> &PrivacyJournal {
        &self.journal
    }

    pub const fn mode(&self) -> PolicyMode {
        self.mode
    }

    pub const fn policy(&self) -> PolicyService {
        self.policy
    }

    /// Registers a content-free dependency link from a source resource to a
    /// derivative surface (`fts5_index`, `embeddings`, `summaries`, `caches`,
    /// `derived_artifacts`, `replay_payloads`).
    pub async fn register_dependency_link(
        &self,
        source_kind: DeletionTargetKind,
        source_id: &str,
        surface: DeletionSurfaceKind,
        derivative_ref: &str,
        now: &str,
    ) -> Result<(), DeletionJournalError> {
        let now_iso = format_utc(validate_utc_timestamp(now, "now")?);
        let trimmed = derivative_ref.trim();
        if trimmed.is_empty() || trimmed.len() > 200 || trimmed.contains('\0') {
            return Err(DeletionJournalError::Validation(DeletionValidationError {
                field: "derivative_ref",
                code: "invalid_value",
                detail: "derivative_ref must be 1..=200 non-empty characters without NUL",
            }));
        }
        let digest = compute_resource_digest(source_id);
        sqlx::query(
            "INSERT OR IGNORE INTO deletion_dependency_links (
                 source_kind, source_id_digest, derivative_surface, derivative_ref, created_at
             ) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(source_kind.as_str())
        .bind(&digest)
        .bind(surface.as_str())
        .bind(trimmed)
        .bind(&now_iso)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Immediately forgets a saved memory via [`MemoryStore::forget_memory`],
    /// registers derivative dependency links, and appends a content-free
    /// integrity-chained tombstone to `privacy-journal.sqlite3`.
    pub async fn forget_memory(
        &self,
        memory_store: &MemoryStore,
        caller: &ResolvedCaller,
        memory_id: &str,
        req: ForgetMemoryRequest,
    ) -> Result<ForgetMemoryJournalOutcome, DeletionJournalError> {
        // Fail closed before mutating if the independent journal is tampered.
        self.journal.verify_integrity().await?;

        let now = req.now.clone();
        let forget = memory_store.forget_memory(caller, memory_id, req).await?;

        let journal_entry = self
            .record_memory_forget_tombstone(
                caller.initiating_user_id().as_str(),
                memory_id,
                &forget.result.deletion_id,
                forget.owner_policy_version,
                forget.owner_revocation_epoch,
                &now,
            )
            .await?;

        Ok(ForgetMemoryJournalOutcome {
            forget,
            journal_entry,
        })
    }

    /// Appends the content-free integrity-chained tombstone and registers
    /// derivative dependency links for a memory that was forgotten via
    /// `MemoryStore::forget_memory` (idempotent per `(deletion_id, digest)`).
    pub async fn record_memory_forget_tombstone(
        &self,
        owner_principal_id: &str,
        memory_id: &str,
        deletion_id: &str,
        policy_version: u64,
        revocation_epoch: u64,
        now: &str,
    ) -> Result<JournalEntry, DeletionJournalError> {
        let now_iso = format_utc(validate_utc_timestamp(now, "now")?);
        let target_digest = compute_resource_digest(memory_id);
        let owner_digest = compute_resource_digest(owner_principal_id);

        // Register derivative surfaces discovered for this memory.
        for (surface, derivative_ref) in [
            (DeletionSurfaceKind::PrimaryStore, "memories"),
            (DeletionSurfaceKind::Fts5Index, "memories_fts"),
            (DeletionSurfaceKind::Summaries, "room_snapshots"),
            (DeletionSurfaceKind::Caches, "owner_runtime_caches"),
            (DeletionSurfaceKind::DerivedArtifacts, "resource_states"),
            (DeletionSurfaceKind::ReplayPayloads, "durable_events"),
        ] {
            sqlx::query(
                "INSERT OR IGNORE INTO deletion_dependency_links (
                     source_kind, source_id_digest, derivative_surface, derivative_ref, created_at
                 ) VALUES ('saved_memory', ?, ?, ?, ?)",
            )
            .bind(&target_digest)
            .bind(surface.as_str())
            .bind(derivative_ref)
            .bind(&now_iso)
            .execute(&self.pool)
            .await?;
        }

        // Update backup_retention_notice on the deletion job to ensure explicit
        // saved-memory vs conversation-history distinction is always surfaced.
        let _ = sqlx::query(
            "UPDATE deletion_jobs
             SET backup_retention_notice = ?
             WHERE deletion_id = ?",
        )
        .bind(DEFAULT_BACKUP_RETENTION_NOTICE)
        .bind(deletion_id)
        .execute(&self.pool)
        .await;

        if let Some(existing) = self
            .journal
            .find_entry_by_deletion_id(deletion_id, &target_digest)
            .await?
        {
            return Ok(existing);
        }

        self.journal
            .append_tombstone(AppendJournalEntryRequest {
                target_kind: JournalTargetKind::SavedMemory,
                target_id_digest: target_digest,
                owner_principal_digest: owner_digest,
                deletion_id: Some(deletion_id.to_owned()),
                policy_version: policy_version.max(1),
                revocation_epoch,
                reason_code: JournalReasonCode::UserForgotten,
                recorded_at: now_iso,
            })
            .await
    }

    /// Appends a content-free integrity-chained revocation marker for a revoked
    /// personal service binding.
    pub async fn record_service_revocation(
        &self,
        owner_principal_id: &str,
        binding_id: &str,
        policy_version: u64,
        revocation_epoch: u64,
        now: &str,
    ) -> Result<JournalEntry, DeletionJournalError> {
        let now_iso = format_utc(validate_utc_timestamp(now, "now")?);
        self.journal
            .append_revocation(AppendJournalEntryRequest {
                target_kind: JournalTargetKind::ServiceBinding,
                target_id_digest: compute_resource_digest(binding_id),
                owner_principal_digest: compute_resource_digest(owner_principal_id),
                deletion_id: None,
                policy_version: policy_version.max(1),
                revocation_epoch,
                reason_code: JournalReasonCode::ServiceRevoked,
                recorded_at: now_iso,
            })
            .await
    }

    /// Appends a content-free integrity-chained revocation marker for a revoked
    /// bot grant or room grant.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_grant_revocation(
        &self,
        owner_principal_id: &str,
        target_kind: JournalTargetKind,
        binding_id: &str,
        grantee_id: &str,
        policy_version: u64,
        revocation_epoch: u64,
        now: &str,
    ) -> Result<JournalEntry, DeletionJournalError> {
        let reason_code = match target_kind {
            JournalTargetKind::BotGrant => JournalReasonCode::BotGrantRevoked,
            JournalTargetKind::RoomGrant => JournalReasonCode::RoomGrantRevoked,
            _ => {
                return Err(DeletionJournalError::Validation(DeletionValidationError {
                    field: "target_kind",
                    code: "invalid_enum",
                    detail: "grant revocation requires bot_grant or room_grant target_kind",
                }));
            }
        };
        let now_iso = format_utc(validate_utc_timestamp(now, "now")?);
        self.journal
            .append_revocation(AppendJournalEntryRequest {
                target_kind,
                target_id_digest: compute_grant_digest(binding_id, grantee_id),
                owner_principal_digest: compute_resource_digest(owner_principal_id),
                deletion_id: None,
                policy_version: policy_version.max(1),
                revocation_epoch,
                reason_code,
                recorded_at: now_iso,
            })
            .await
    }

    /// Immediately marks an expired temporary room unavailable, appends a
    /// content-free tombstone to `privacy-journal.sqlite3`, and queues tracked
    /// cross-surface purge work (`conversation_history_unaffected = false`,
    /// `<= 1h` target) for [`PurgeWorker`].
    pub async fn expire_temporary_room(
        &self,
        room_id: &RoomId,
        now: &str,
    ) -> Result<TemporaryRoomDeletionOutcome, DeletionJournalError> {
        self.journal.verify_integrity().await?;
        let now_dt = validate_utc_timestamp(now, "now")?;
        let now_iso = format_utc(now_dt);

        let mut tx = begin_immediate(&self.pool).await?;

        let row = sqlx::query(
            "SELECT r.owner_principal_id, rs.room_kind, rs.room_status, rs.expires_at,
                    rs.policy_revision, rs.roster_revision
             FROM rooms r
             JOIN room_settings rs ON rs.room_id = r.id
             WHERE r.id = ?",
        )
        .bind(room_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;

        let Some(row) = row else {
            return Err(DeletionJournalError::NotFound);
        };

        let owner_id: String = row.try_get("owner_principal_id")?;
        let room_kind: String = row.try_get("room_kind")?;
        let room_status: String = row.try_get("room_status")?;
        let expires_at: Option<String> = row.try_get("expires_at")?;
        let policy_revision = non_neg_u64(
            row.try_get::<i64, _>("policy_revision")?,
            "invalid room policy_revision",
        )?;

        if room_kind != "temporary" {
            return Err(DeletionJournalError::Conflict {
                code: PrivacyConflictCode::PolicyChanged,
                detail: "only temporary rooms can undergo temporary-room expiry",
            });
        }
        let Some(expires_at_str) = expires_at else {
            return Err(DeletionJournalError::CorruptData(
                "temporary room missing expires_at",
            ));
        };
        let expires_dt = validate_utc_timestamp(&expires_at_str, "expires_at")?;
        if expires_dt > now_dt && room_status == "active" {
            return Err(DeletionJournalError::Conflict {
                code: PrivacyConflictCode::PolicyChanged,
                detail: "temporary room has not yet reached its expiry deadline",
            });
        }

        // Immediately make room content unavailable: mark room expired, scrub title,
        // cancel invitations, and record room_tombstones (with purged_at = NULL until PurgeWorker finishes).
        if room_status != "expired" {
            sqlx::query(
                "UPDATE room_settings
                 SET room_status = 'expired',
                     policy_revision = ?,
                     updated_at = ?
                 WHERE room_id = ?",
            )
            .bind(checked_i64(
                policy_revision.saturating_add(1),
                "policy_revision overflow",
            )?)
            .bind(&now_iso)
            .bind(room_id.as_str())
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE rooms SET title = ? WHERE id = ?")
            .bind(EXPIRED_ROOM_TITLE_PLACEHOLDER)
            .bind(room_id.as_str())
            .execute(&mut *tx)
            .await?;

        sqlx::query(
            "INSERT OR IGNORE INTO room_tombstones (room_id, expired_at, purged_at, policy_reason)
             VALUES (?, ?, NULL, ?)",
        )
        .bind(room_id.as_str())
        .bind(&expires_at_str)
        .bind(EXPIRED_ROOM_POLICY_REASON)
        .execute(&mut *tx)
        .await?;

        // Immediately invalidate pending disclosures and bump owner revocation epoch.
        sqlx::query(
            "UPDATE disclosure_proposals
             SET status = 'invalidated',
                 invalidation_reason = 'temporary_room_expired',
                 revision = revision + 1,
                 updated_at = ?
             WHERE destination_room_id = ? AND status = 'pending'",
        )
        .bind(&now_iso)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?;

        let (owner_policy_version, owner_revocation_epoch) =
            bump_owner_policy_and_revocation_epoch(&mut tx, &owner_id, &now_iso).await?;

        let target_digest = compute_resource_digest(room_id.as_str());

        // Check if a deletion job already exists for this expired temporary room.
        let existing_job_id: Option<String> = sqlx::query_scalar(
            "SELECT deletion_id FROM deletion_jobs
             WHERE target_kind = 'temporary_room' AND target_id_digest = ?
             ORDER BY requested_at ASC
             LIMIT 1",
        )
        .bind(&target_digest)
        .fetch_optional(&mut *tx)
        .await?;

        let deletion_id = if let Some(existing_id) = existing_job_id {
            existing_id
        } else {
            let new_id =
                allocate_unique_deletion_id(&mut tx, &owner_id, &target_digest, &now_iso).await?;
            sqlx::query(
                "INSERT INTO deletion_jobs (
                     deletion_id, owner_principal_id, target_kind, target_id_digest,
                     status, immediately_unavailable, conversation_history_unaffected,
                     purge_target_seconds, backup_retention_days, backup_retention_notice,
                     revision, requested_at, updated_at, completed_at
                 ) VALUES (?, ?, 'temporary_room', ?, 'queued', 1, 0, ?, ?, ?, 1, ?, ?, NULL)",
            )
            .bind(&new_id)
            .bind(&owner_id)
            .bind(&target_digest)
            .bind(i64::from(DEFAULT_PURGE_TARGET_SECONDS))
            .bind(i64::from(DEFAULT_BACKUP_RETENTION_DAYS))
            .bind(TEMPORARY_ROOM_BACKUP_NOTICE)
            .bind(&now_iso)
            .bind(&now_iso)
            .execute(&mut *tx)
            .await?;

            let has_embedding_links: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM deletion_dependency_links
                 WHERE source_kind = 'temporary_room'
                   AND source_id_digest = ?
                   AND derivative_surface = 'embeddings'",
            )
            .bind(&target_digest)
            .fetch_one(&mut *tx)
            .await?;

            for surface in DELETION_SURFACES {
                let status =
                    if surface == DeletionSurfaceKind::Embeddings && has_embedding_links == 0 {
                        DeletionSurfaceStatus::NotApplicable
                    } else {
                        DeletionSurfaceStatus::Pending
                    };
                sqlx::query(
                    "INSERT INTO deletion_surface_progress (deletion_id, surface, status, updated_at)
                     VALUES (?, ?, ?, ?)",
                )
                .bind(&new_id)
                .bind(surface.as_str())
                .bind(status.as_str())
                .bind(&now_iso)
                .execute(&mut *tx)
                .await?;
            }

            for (surface, derivative_ref) in [
                (DeletionSurfaceKind::PrimaryStore, "room_messages"),
                (DeletionSurfaceKind::PrimaryStore, "documents"),
                (DeletionSurfaceKind::Fts5Index, "room_search_fts"),
                (DeletionSurfaceKind::Fts5Index, "document_chunks_fts"),
                (DeletionSurfaceKind::Summaries, "room_mandate_versions"),
                (DeletionSurfaceKind::Caches, "room_runtime_caches"),
                (DeletionSurfaceKind::DerivedArtifacts, "room_snapshots"),
                (DeletionSurfaceKind::ReplayPayloads, "durable_events"),
            ] {
                sqlx::query(
                    "INSERT OR IGNORE INTO deletion_dependency_links (
                         source_kind, source_id_digest, derivative_surface, derivative_ref, created_at
                     ) VALUES ('temporary_room', ?, ?, ?, ?)",
                )
                .bind(&target_digest)
                .bind(surface.as_str())
                .bind(derivative_ref)
                .bind(&now_iso)
                .execute(&mut *tx)
                .await?;
            }

            new_id
        };

        let deletion_record = load_deletion_record_tx(&mut tx, &deletion_id).await?;
        tx.commit().await?;

        let journal_entry = if let Some(existing) = self
            .journal
            .find_entry_by_deletion_id(&deletion_id, &target_digest)
            .await?
        {
            existing
        } else {
            self.journal
                .append_tombstone(AppendJournalEntryRequest {
                    target_kind: JournalTargetKind::TemporaryRoom,
                    target_id_digest: target_digest.clone(),
                    owner_principal_digest: compute_resource_digest(&owner_id),
                    deletion_id: Some(deletion_id.clone()),
                    policy_version: owner_policy_version,
                    revocation_epoch: owner_revocation_epoch,
                    reason_code: JournalReasonCode::TemporaryRoomExpired,
                    recorded_at: now_iso,
                })
                .await?
        };

        Ok(TemporaryRoomDeletionOutcome {
            room_id: room_id.as_str().to_owned(),
            deletion_id,
            target_id_digest: target_digest,
            journal_entry,
            deletion_record,
        })
    }

    /// Sweeps all saved memories whose `expires_at <= now`, immediately making
    /// them unavailable for retrieval, appending content-free tombstones to
    /// `privacy-journal.sqlite3`, and queuing tracked cross-surface purge jobs.
    pub async fn sweep_expired_memories(
        &self,
        now: &str,
    ) -> Result<Vec<MemoryRetentionExpiryOutcome>, DeletionJournalError> {
        self.journal.verify_integrity().await?;
        let now_dt = validate_utc_timestamp(now, "now")?;
        let now_iso = format_utc(now_dt);

        let candidate_rows = sqlx::query(
            "SELECT memory_id, owner_principal_id, expires_at, revision
             FROM memories
             WHERE status NOT IN ('forgetting', 'forgotten')
               AND expires_at IS NOT NULL
             ORDER BY expires_at ASC, memory_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut outcomes = Vec::new();
        for row in candidate_rows {
            let memory_id: String = row.try_get("memory_id")?;
            let owner_id: String = row.try_get("owner_principal_id")?;
            let expires_at: String = row.try_get("expires_at")?;
            let revision = non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?;

            let expires_dt = match validate_utc_timestamp(&expires_at, "expires_at") {
                Ok(dt) => dt,
                Err(_) => continue,
            };
            if expires_dt > now_dt {
                continue;
            }

            let mut tx = begin_immediate(&self.pool).await?;
            let (next_policy_version, next_revocation_epoch) =
                bump_owner_policy_and_revocation_epoch(&mut tx, &owner_id, &now_iso).await?;

            // Immediately scrub primary content and remove from FTS5 via trigger.
            let updated = sqlx::query(
                "UPDATE memories
                 SET subject = '[forgotten]',
                     content = '[forgotten]',
                     visibility = 'deleted',
                     status = 'forgotten',
                     excluded_from_recall = 1,
                     revision = ?,
                     policy_version = ?,
                     updated_at = ?,
                     updated_by_principal_id = ?
                 WHERE memory_id = ? AND status NOT IN ('forgetting', 'forgotten')",
            )
            .bind(checked_i64(
                revision.saturating_add(1),
                "revision overflow",
            )?)
            .bind(checked_i64(next_policy_version, "policy_version overflow")?)
            .bind(&now_iso)
            .bind(&owner_id)
            .bind(&memory_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();

            if updated == 0 {
                tx.commit().await?;
                continue;
            }

            let target_digest = compute_resource_digest(&memory_id);
            let deletion_id =
                allocate_unique_deletion_id(&mut tx, &owner_id, &target_digest, &now_iso).await?;

            sqlx::query(
                "INSERT INTO deletion_jobs (
                     deletion_id, owner_principal_id, target_kind, target_id_digest,
                     status, immediately_unavailable, conversation_history_unaffected,
                     purge_target_seconds, backup_retention_days, backup_retention_notice,
                     revision, requested_at, updated_at, completed_at
                 ) VALUES (?, ?, 'saved_memory', ?, 'in_progress', 1, 1, ?, ?, ?, 1, ?, ?, NULL)",
            )
            .bind(&deletion_id)
            .bind(&owner_id)
            .bind(&target_digest)
            .bind(i64::from(DEFAULT_PURGE_TARGET_SECONDS))
            .bind(i64::from(DEFAULT_BACKUP_RETENTION_DAYS))
            .bind(DEFAULT_BACKUP_RETENTION_NOTICE)
            .bind(&now_iso)
            .bind(&now_iso)
            .execute(&mut *tx)
            .await?;

            for surface in DELETION_SURFACES {
                let status = match surface {
                    DeletionSurfaceKind::PrimaryStore | DeletionSurfaceKind::Fts5Index => {
                        DeletionSurfaceStatus::Purged
                    }
                    DeletionSurfaceKind::Embeddings => DeletionSurfaceStatus::NotApplicable,
                    _ => DeletionSurfaceStatus::Pending,
                };
                sqlx::query(
                    "INSERT INTO deletion_surface_progress (deletion_id, surface, status, updated_at)
                     VALUES (?, ?, ?, ?)",
                )
                .bind(&deletion_id)
                .bind(surface.as_str())
                .bind(status.as_str())
                .bind(&now_iso)
                .execute(&mut *tx)
                .await?;
            }

            for (surface, derivative_ref) in [
                (DeletionSurfaceKind::PrimaryStore, "memories"),
                (DeletionSurfaceKind::Fts5Index, "memories_fts"),
                (DeletionSurfaceKind::Summaries, "room_snapshots"),
                (DeletionSurfaceKind::Caches, "owner_runtime_caches"),
                (DeletionSurfaceKind::DerivedArtifacts, "resource_states"),
                (DeletionSurfaceKind::ReplayPayloads, "durable_events"),
            ] {
                sqlx::query(
                    "INSERT OR IGNORE INTO deletion_dependency_links (
                         source_kind, source_id_digest, derivative_surface, derivative_ref, created_at
                     ) VALUES ('saved_memory', ?, ?, ?, ?)",
                )
                .bind(&target_digest)
                .bind(surface.as_str())
                .bind(derivative_ref)
                .bind(&now_iso)
                .execute(&mut *tx)
                .await?;
            }

            tx.commit().await?;

            let journal_entry = self
                .journal
                .append_tombstone(AppendJournalEntryRequest {
                    target_kind: JournalTargetKind::SavedMemory,
                    target_id_digest: target_digest.clone(),
                    owner_principal_digest: compute_resource_digest(&owner_id),
                    deletion_id: Some(deletion_id.clone()),
                    policy_version: next_policy_version,
                    revocation_epoch: next_revocation_epoch,
                    reason_code: JournalReasonCode::RetentionExpired,
                    recorded_at: now_iso.clone(),
                })
                .await?;

            outcomes.push(MemoryRetentionExpiryOutcome {
                memory_id,
                deletion_id,
                target_id_digest: target_digest,
                journal_entry,
            });
        }

        Ok(outcomes)
    }

    /// Lists tracked cross-surface deletion status records for the
    /// authenticated human owner matching `GET /api/v1/me/deletions`.
    pub async fn list_deletions(
        &self,
        caller: &ResolvedCaller,
        filter: ListDeletionsFilter,
        timestamp_epoch_ms: u64,
    ) -> Result<DeletionStatusListRecord, DeletionJournalError> {
        list_deletions_from_pool(&self.pool, self.mode, caller, filter, timestamp_epoch_ms).await
    }

    /// Blocks replay, retry, migration or re-creation of a tombstoned memory.
    pub async fn guard_memory_write(&self, memory_id: &str) -> Result<(), DeletionJournalError> {
        self.journal
            .assert_not_tombstoned(JournalTargetKind::SavedMemory, memory_id)
            .await
    }

    /// Blocks replay, retry or reactivation of a tombstoned temporary room.
    pub async fn guard_temporary_room_access(
        &self,
        room_id: &str,
    ) -> Result<(), DeletionJournalError> {
        self.journal
            .assert_not_tombstoned(JournalTargetKind::TemporaryRoom, room_id)
            .await
    }

    /// Blocks replay, retry or reactivation of a revoked service binding.
    pub async fn guard_service_binding_activation(
        &self,
        binding_id: &str,
    ) -> Result<(), DeletionJournalError> {
        let digest = compute_resource_digest(binding_id);
        self.journal
            .assert_not_revoked(JournalTargetKind::ServiceBinding, &digest)
            .await
    }

    /// Blocks replay, retry or reactivation of a revoked bot grant (or a grant
    /// belonging to a revoked service binding).
    pub async fn guard_bot_grant_activation(
        &self,
        binding_id: &str,
        bot_id: &str,
    ) -> Result<(), DeletionJournalError> {
        self.guard_service_binding_activation(binding_id).await?;
        let digest = compute_grant_digest(binding_id, bot_id);
        self.journal
            .assert_not_revoked(JournalTargetKind::BotGrant, &digest)
            .await
    }

    /// Blocks replay, retry or reactivation of a revoked room grant (or a grant
    /// belonging to a revoked service binding).
    pub async fn guard_room_grant_activation(
        &self,
        binding_id: &str,
        room_id: &str,
    ) -> Result<(), DeletionJournalError> {
        self.guard_service_binding_activation(binding_id).await?;
        let digest = compute_grant_digest(binding_id, room_id);
        self.journal
            .assert_not_revoked(JournalTargetKind::RoomGrant, &digest)
            .await
    }

    /// Rebuilds `memories_fts` strictly excluding forgotten rows AND any row
    /// whose `memory_id` digest is tombstoned in `privacy-journal.sqlite3`
    /// (preventing reindexing from resurrecting forgotten items).
    pub async fn reindex_memories_fts_safely(&self) -> Result<ReindexReport, DeletionJournalError> {
        self.journal.verify_integrity().await?;
        let tombstones = self.journal.all_tombstoned_digests().await?;
        let memory_tombstones: HashSet<String> = tombstones
            .into_iter()
            .filter_map(|(kind, digest)| (kind == JournalTargetKind::SavedMemory).then_some(digest))
            .collect();

        let mut tx = begin_immediate(&self.pool).await?;
        let rows = sqlx::query(
            "SELECT memory_rowid, memory_id, owner_principal_id, subject, content, status, revision, policy_version, updated_at
             FROM memories
             ORDER BY memory_rowid ASC",
        )
        .fetch_all(&mut *tx)
        .await?;

        let mut blocked: u64 = 0;
        let mut indexed: u64 = 0;

        // First scrub any tombstoned row that might have reappeared via migration/restore.
        for row in &rows {
            let memory_id: String = row.try_get("memory_id")?;
            let owner_id: String = row.try_get("owner_principal_id")?;
            let status: String = row.try_get("status")?;
            let revision = non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?;
            let policy_version = non_neg_u64(
                row.try_get::<i64, _>("policy_version")?,
                "invalid policy_version",
            )?;
            let updated_at: String = row.try_get("updated_at")?;
            let digest = compute_resource_digest(&memory_id);

            if memory_tombstones.contains(&digest) {
                blocked = blocked.saturating_add(1);
                if status != "forgotten" {
                    sqlx::query(
                        "UPDATE memories
                         SET subject = '[forgotten]',
                             content = '[forgotten]',
                             visibility = 'deleted',
                             status = 'forgotten',
                             excluded_from_recall = 1,
                             revision = ?,
                             policy_version = ?,
                             updated_at = ?,
                             updated_by_principal_id = ?
                         WHERE memory_id = ?",
                    )
                    .bind(checked_i64(
                        revision.saturating_add(1),
                        "revision overflow",
                    )?)
                    .bind(checked_i64(
                        policy_version.saturating_add(1),
                        "policy_version overflow",
                    )?)
                    .bind(&updated_at)
                    .bind(&owner_id)
                    .bind(&memory_id)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }

        // Clear all FTS5 postings and repopulate strictly from live, non-tombstoned rows.
        sqlx::query("INSERT INTO memories_fts(memories_fts) VALUES ('delete-all')")
            .execute(&mut *tx)
            .await?;

        let fresh_rows = sqlx::query(
            "SELECT memory_rowid, memory_id, subject, content, status
             FROM memories
             WHERE status NOT IN ('forgetting', 'forgotten')
             ORDER BY memory_rowid ASC",
        )
        .fetch_all(&mut *tx)
        .await?;

        for row in fresh_rows {
            let rowid: i64 = row.try_get("memory_rowid")?;
            let memory_id: String = row.try_get("memory_id")?;
            let subject: String = row.try_get("subject")?;
            let content: String = row.try_get("content")?;
            let digest = compute_resource_digest(&memory_id);
            if memory_tombstones.contains(&digest) {
                continue;
            }
            sqlx::query("INSERT INTO memories_fts (rowid, subject, content) VALUES (?, ?, ?)")
                .bind(rowid)
                .bind(&subject)
                .bind(&content)
                .execute(&mut *tx)
                .await?;
            indexed = indexed.saturating_add(1);
        }

        tx.commit().await?;
        Ok(ReindexReport {
            indexed_rows: indexed,
            blocked_tombstoned_rows: blocked,
        })
    }

    /// Rebuilds `room_search_fts` strictly excluding documents belonging to
    /// temporary rooms tombstoned in `privacy-journal.sqlite3`.
    pub async fn reindex_room_search_fts_safely(
        &self,
    ) -> Result<ReindexReport, DeletionJournalError> {
        self.journal.verify_integrity().await?;
        let tombstones = self.journal.all_tombstoned_digests().await?;
        let room_tombstones: HashSet<String> = tombstones
            .into_iter()
            .filter_map(|(kind, digest)| {
                (kind == JournalTargetKind::TemporaryRoom).then_some(digest)
            })
            .collect();

        let mut tx = begin_immediate(&self.pool).await?;
        let doc_rooms: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT room_id FROM room_search_documents")
                .fetch_all(&mut *tx)
                .await?;

        let mut blocked: u64 = 0;
        for room_id in doc_rooms {
            if room_tombstones.contains(&compute_resource_digest(&room_id)) {
                let removed = sqlx::query("DELETE FROM room_search_documents WHERE room_id = ?")
                    .bind(&room_id)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                blocked = blocked.saturating_add(removed);
            }
        }

        sqlx::query("INSERT INTO room_search_fts(room_search_fts) VALUES ('rebuild')")
            .execute(&mut *tx)
            .await?;

        let indexed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM room_search_documents")
            .fetch_one(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(ReindexReport {
            indexed_rows: non_neg_u64(indexed, "invalid search doc count")?,
            blocked_tombstoned_rows: blocked,
        })
    }

    /// Reconciles the entire `store.sqlite3` database against the independent
    /// `privacy-journal.sqlite3` (used after restart, migration, retry or
    /// backup restore) so tombstoned memories, expired temporary rooms, revoked
    /// service bindings and revoked grants can never return (R015, D010).
    ///
    /// Fails closed if `privacy-journal.sqlite3` fails integrity verification.
    pub async fn reconcile_against_journal(
        &self,
        now: &str,
    ) -> Result<ReconciliationReport, DeletionJournalError> {
        let integrity = self.journal.verify_integrity().await?;
        let now_iso = format_utc(validate_utc_timestamp(now, "now")?);

        let tombstones = self.journal.all_tombstoned_digests().await?;
        let revocations = self.journal.all_revoked_digests().await?;

        let memory_tombstones: HashSet<String> = tombstones
            .iter()
            .filter(|(k, _)| *k == JournalTargetKind::SavedMemory)
            .map(|(_, d)| d.clone())
            .collect();
        let room_tombstones: HashSet<String> = tombstones
            .iter()
            .filter(|(k, _)| *k == JournalTargetKind::TemporaryRoom)
            .map(|(_, d)| d.clone())
            .collect();
        let binding_revocations: HashSet<String> = revocations
            .iter()
            .filter(|(k, _)| *k == JournalTargetKind::ServiceBinding)
            .map(|(_, d)| d.clone())
            .collect();
        let bot_grant_revocations: HashSet<String> = revocations
            .iter()
            .filter(|(k, _)| *k == JournalTargetKind::BotGrant)
            .map(|(_, d)| d.clone())
            .collect();
        let room_grant_revocations: HashSet<String> = revocations
            .iter()
            .filter(|(k, _)| *k == JournalTargetKind::RoomGrant)
            .map(|(_, d)| d.clone())
            .collect();

        let mut report = ReconciliationReport {
            journal_entries_checked: integrity.entry_count,
            ..ReconciliationReport::default()
        };

        let mut tx = begin_immediate(&self.pool).await?;

        // 1. Scrub any resurrected tombstoned memories.
        if !memory_tombstones.is_empty() {
            let mem_rows = sqlx::query(
                "SELECT memory_id, owner_principal_id, status, subject, content, revision, policy_version
                 FROM memories",
            )
            .fetch_all(&mut *tx)
            .await?;

            for row in mem_rows {
                let memory_id: String = row.try_get("memory_id")?;
                let digest = compute_resource_digest(&memory_id);
                if !memory_tombstones.contains(&digest) {
                    continue;
                }
                let owner_id: String = row.try_get("owner_principal_id")?;
                let status: String = row.try_get("status")?;
                let subject: String = row.try_get("subject")?;
                let content: String = row.try_get("content")?;
                let revision = non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?;
                let policy_version = non_neg_u64(
                    row.try_get::<i64, _>("policy_version")?,
                    "invalid policy_version",
                )?;

                if status != "forgotten" || subject != "[forgotten]" || content != "[forgotten]" {
                    sqlx::query(
                        "UPDATE memories
                         SET subject = '[forgotten]',
                             content = '[forgotten]',
                             visibility = 'deleted',
                             status = 'forgotten',
                             excluded_from_recall = 1,
                             revision = ?,
                             policy_version = ?,
                             updated_at = ?,
                             updated_by_principal_id = ?
                         WHERE memory_id = ?",
                    )
                    .bind(checked_i64(
                        revision.saturating_add(1),
                        "revision overflow",
                    )?)
                    .bind(checked_i64(
                        policy_version.saturating_add(1),
                        "policy_version overflow",
                    )?)
                    .bind(&now_iso)
                    .bind(&owner_id)
                    .bind(&memory_id)
                    .execute(&mut *tx)
                    .await?;
                    report.memories_scrubbed = report.memories_scrubbed.saturating_add(1);
                }

                // Scrub any accepted suggestion carrying duplicated content for this memory.
                sqlx::query("DELETE FROM memory_suggestions WHERE created_memory_id = ?")
                    .bind(&memory_id)
                    .execute(&mut *tx)
                    .await?;
            }

            // Redact removed memory sources inside retained Briefs/snapshots and resource_states.
            let redacted =
                redact_removed_sources_in_store_tx(&mut tx, &memory_tombstones, &now_iso).await?;
            report.brief_citations_redacted =
                report.brief_citations_redacted.saturating_add(redacted);
        }

        // 2. Purge any resurrected tombstoned temporary rooms.
        if !room_tombstones.is_empty() {
            let room_rows = sqlx::query(
                "SELECT r.id, r.title, rs.room_kind, rs.room_status, rs.expires_at, rs.policy_revision
                 FROM rooms r
                 LEFT JOIN room_settings rs ON rs.room_id = r.id",
            )
            .fetch_all(&mut *tx)
            .await?;

            for row in room_rows {
                let room_id: String = row.try_get("id")?;
                let digest = compute_resource_digest(&room_id);
                if !room_tombstones.contains(&digest) {
                    continue;
                }
                let room_kind: Option<String> = row.try_get("room_kind")?;
                let room_status: Option<String> = row.try_get("room_status")?;
                let expires_at: Option<String> = row.try_get("expires_at")?;
                let policy_revision = row
                    .try_get::<Option<i64>, _>("policy_revision")?
                    .and_then(|v| u64::try_from(v).ok())
                    .unwrap_or(1);

                if room_kind.as_deref() == Some("temporary")
                    && room_status.as_deref() != Some("expired")
                {
                    sqlx::query(
                        "UPDATE room_settings
                         SET room_status = 'expired',
                             policy_revision = ?,
                             updated_at = ?
                         WHERE room_id = ?",
                    )
                    .bind(checked_i64(
                        policy_revision.saturating_add(1),
                        "policy_revision overflow",
                    )?)
                    .bind(&now_iso)
                    .bind(&room_id)
                    .execute(&mut *tx)
                    .await?;
                }
                sqlx::query("UPDATE rooms SET title = ? WHERE id = ?")
                    .bind(EXPIRED_ROOM_TITLE_PLACEHOLDER)
                    .bind(&room_id)
                    .execute(&mut *tx)
                    .await?;
                purge_temporary_room_all_surfaces_tx(
                    &mut tx,
                    &room_id,
                    expires_at.as_deref().unwrap_or(&now_iso),
                    &now_iso,
                )
                .await?;
                report.temporary_rooms_purged = report.temporary_rooms_purged.saturating_add(1);
            }
        }

        // 3. Re-enforce revoked service bindings and their grants/pending disclosures.
        if !binding_revocations.is_empty() {
            let binding_rows = sqlx::query(
                "SELECT binding_id, owner_principal_id, status, revision, policy_version, revocation_epoch
                 FROM service_bindings",
            )
            .fetch_all(&mut *tx)
            .await?;

            for row in binding_rows {
                let binding_id: String = row.try_get("binding_id")?;
                if !binding_revocations.contains(&compute_resource_digest(&binding_id)) {
                    continue;
                }
                let owner_id: String = row.try_get("owner_principal_id")?;
                let status: String = row.try_get("status")?;
                let revision = non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?;
                let policy_version = non_neg_u64(
                    row.try_get::<i64, _>("policy_version")?,
                    "invalid policy_version",
                )?;
                let revocation_epoch = non_neg_u64(
                    row.try_get::<i64, _>("revocation_epoch")?,
                    "invalid revocation_epoch",
                )?;

                if status != "revoked" {
                    let (next_pv, next_re) =
                        bump_owner_policy_and_revocation_epoch(&mut tx, &owner_id, &now_iso)
                            .await?;
                    sqlx::query(
                        "UPDATE service_bindings
                         SET status = 'revoked',
                             vault_status = 'revoked',
                             revoked_at = COALESCE(revoked_at, ?),
                             revocation_reason = COALESCE(revocation_reason, 'reconciled_from_privacy_journal'),
                             revision = ?,
                             policy_version = ?,
                             revocation_epoch = ?,
                             updated_at = ?
                         WHERE binding_id = ?",
                    )
                    .bind(&now_iso)
                    .bind(checked_i64(revision.saturating_add(1), "revision overflow")?)
                    .bind(checked_i64(
                        policy_version.max(next_pv),
                        "policy_version overflow",
                    )?)
                    .bind(checked_i64(
                        revocation_epoch.max(next_re),
                        "revocation_epoch overflow",
                    )?)
                    .bind(&now_iso)
                    .bind(&binding_id)
                    .execute(&mut *tx)
                    .await?;
                    report.service_bindings_revoked =
                        report.service_bindings_revoked.saturating_add(1);
                }

                let bot_del =
                    sqlx::query("DELETE FROM service_binding_bot_grants WHERE binding_id = ?")
                        .bind(&binding_id)
                        .execute(&mut *tx)
                        .await?
                        .rows_affected();
                report.bot_grants_revoked = report.bot_grants_revoked.saturating_add(bot_del);

                let room_del =
                    sqlx::query("DELETE FROM service_binding_room_grants WHERE binding_id = ?")
                        .bind(&binding_id)
                        .execute(&mut *tx)
                        .await?
                        .rows_affected();
                report.room_grants_revoked = report.room_grants_revoked.saturating_add(room_del);

                let disc_inv = sqlx::query(
                    "UPDATE disclosure_proposals
                     SET status = 'invalidated',
                         invalidation_reason = 'source_binding_revoked',
                         revision = revision + 1,
                         updated_at = ?
                     WHERE source_binding_id = ? AND status = 'pending'",
                )
                .bind(&now_iso)
                .bind(&binding_id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                report.disclosures_invalidated =
                    report.disclosures_invalidated.saturating_add(disc_inv);
            }
        }

        // 4. Re-enforce individually revoked bot grants and room grants.
        if !bot_grant_revocations.is_empty() {
            let grant_rows =
                sqlx::query("SELECT binding_id, bot_id FROM service_binding_bot_grants")
                    .fetch_all(&mut *tx)
                    .await?;
            for row in grant_rows {
                let binding_id: String = row.try_get("binding_id")?;
                let bot_id: String = row.try_get("bot_id")?;
                if bot_grant_revocations.contains(&compute_grant_digest(&binding_id, &bot_id)) {
                    let del = sqlx::query(
                        "DELETE FROM service_binding_bot_grants
                         WHERE binding_id = ? AND bot_id = ?",
                    )
                    .bind(&binding_id)
                    .bind(&bot_id)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                    report.bot_grants_revoked = report.bot_grants_revoked.saturating_add(del);
                }
            }
        }

        if !room_grant_revocations.is_empty() {
            let grant_rows =
                sqlx::query("SELECT binding_id, room_id FROM service_binding_room_grants")
                    .fetch_all(&mut *tx)
                    .await?;
            for row in grant_rows {
                let binding_id: String = row.try_get("binding_id")?;
                let room_id: String = row.try_get("room_id")?;
                if room_grant_revocations.contains(&compute_grant_digest(&binding_id, &room_id)) {
                    let del = sqlx::query(
                        "DELETE FROM service_binding_room_grants
                         WHERE binding_id = ? AND room_id = ?",
                    )
                    .bind(&binding_id)
                    .bind(&room_id)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                    report.room_grants_revoked = report.room_grants_revoked.saturating_add(del);
                }
            }
        }

        tx.commit().await?;

        drain_document_blob_gc_queue(
            &self.pool,
            self.document_vault_root.as_deref(),
            "unreferenced document blobs require DeletionCoordinator::with_document_vault_root",
        )
        .await?;

        // Re-verify FTS5 indexes cannot retain tombstoned rows.
        if !memory_tombstones.is_empty() {
            let _ = self.reindex_memories_fts_safely().await?;
        }
        if !room_tombstones.is_empty() {
            let _ = self.reindex_room_search_fts_safely().await?;
        }

        Ok(report)
    }
}

/// Standalone query helper for `GET /api/v1/me/deletions` backed directly by
/// `store.sqlite3` (`deletion_jobs` + `deletion_surface_progress`).
pub async fn list_deletions_from_pool(
    pool: &SqlitePool,
    mode: PolicyMode,
    caller: &ResolvedCaller,
    filter: ListDeletionsFilter,
    timestamp_epoch_ms: u64,
) -> Result<DeletionStatusListRecord, DeletionJournalError> {
    if caller.bot_attribution().is_some()
        || !matches!(caller.identity(), CallerIdentity::Human { .. })
    {
        return Err(deny_deletion_access(
            mode,
            PolicyDenialReason::BotMutationDenied,
            caller,
            timestamp_epoch_ms,
        ));
    }

    let limit = match filter.limit {
        Some(0) => {
            return Err(DeletionJournalError::Validation(DeletionValidationError {
                field: "limit",
                code: "out_of_range",
                detail: "limit must be between 1 and 100",
            }));
        }
        Some(n) if n > MAX_LIST_LIMIT => {
            return Err(DeletionJournalError::Validation(DeletionValidationError {
                field: "limit",
                code: "out_of_range",
                detail: "limit must be between 1 and 100",
            }));
        }
        Some(n) => n,
        None => DEFAULT_LIST_LIMIT,
    };

    let offset = match filter.cursor.as_deref() {
        Some(raw) => parse_offset_cursor(raw)?,
        None => 0,
    };

    let owner_id = caller.initiating_user_id().as_str();
    let mut conn = pool.acquire().await?;

    let rows = sqlx::query(
        "SELECT deletion_id, owner_principal_id, target_kind, target_id_digest,
                status, immediately_unavailable, conversation_history_unaffected,
                purge_target_seconds, backup_retention_days, backup_retention_notice,
                revision, requested_at, updated_at, completed_at
         FROM deletion_jobs
         WHERE owner_principal_id = ?
         ORDER BY requested_at DESC, deletion_id DESC",
    )
    .bind(owner_id)
    .fetch_all(&mut *conn)
    .await?;

    let mut outstanding_count: u64 = 0;
    let mut completed_count: u64 = 0;
    let mut matched = Vec::new();

    for row in rows {
        let target_kind = DeletionTargetKind::parse(&row.try_get::<String, _>("target_kind")?)?;
        if let Some(filter_kind) = filter.target_kind {
            if target_kind != filter_kind {
                continue;
            }
        }
        let status = DeletionJobStatus::parse(&row.try_get::<String, _>("status")?)?;
        if status == DeletionJobStatus::Completed {
            completed_count = completed_count.saturating_add(1);
        } else {
            outstanding_count = outstanding_count.saturating_add(1);
        }

        if let Some(filter_status) = filter.status {
            if status != filter_status {
                continue;
            }
        }

        let deletion_id: String = row.try_get("deletion_id")?;
        let surfaces = load_surface_progress(&mut conn, &deletion_id).await?;
        matched.push(DeletionStatusRecord {
            deletion_id,
            owner_principal_id: row.try_get("owner_principal_id")?,
            target_kind,
            target_id_digest: row.try_get("target_id_digest")?,
            status,
            immediately_unavailable: row.try_get::<i64, _>("immediately_unavailable")? != 0,
            conversation_history_unaffected: row
                .try_get::<i64, _>("conversation_history_unaffected")?
                != 0,
            surfaces,
            purge_target_seconds: u32::try_from(row.try_get::<i64, _>("purge_target_seconds")?)
                .map_err(|_| DeletionJournalError::CorruptData("invalid purge_target_seconds"))?,
            backup_retention_days: u32::try_from(row.try_get::<i64, _>("backup_retention_days")?)
                .map_err(|_| {
                DeletionJournalError::CorruptData("invalid backup_retention_days")
            })?,
            backup_retention_notice: row.try_get("backup_retention_notice")?,
            revision: non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?,
            requested_at: row.try_get("requested_at")?,
            completed_at: row.try_get("completed_at")?,
        });
    }

    let total = matched.len() as u64;
    let end = offset.saturating_add(limit).min(matched.len());
    let page = if offset < matched.len() {
        matched[offset..end].to_vec()
    } else {
        Vec::new()
    };
    let next_cursor = if end < matched.len() {
        Some(format!("off_{end}"))
    } else {
        None
    };

    Ok(DeletionStatusListRecord {
        principal_id: owner_id.to_owned(),
        items: page,
        outstanding_count,
        completed_count,
        backup_retention_days: DEFAULT_BACKUP_RETENTION_DAYS,
        backup_retention_notice: DEFAULT_BACKUP_RETENTION_NOTICE.to_owned(),
        next_cursor,
        total,
    })
}

// ============================================================================
// Resumable PurgeWorker (`<= 1h` target)
// ============================================================================

/// Durable, resumable cross-surface purge worker executing pending work from
/// `deletion_jobs` and `deletion_surface_progress`.
///
/// Interrupted execution leaves pending content inaccessible and persists
/// surface-level completion monotonically so a restarted `PurgeWorker` resumes
/// strictly from remaining surfaces until all 7 surfaces reach `purged` or
/// `not_applicable`.
pub struct PurgeWorker {
    pool: SqlitePool,
    journal: PrivacyJournal,
    mode: PolicyMode,
    hooks: HashMap<DeletionSurfaceKind, Arc<dyn SurfacePurgeHook>>,
    max_surfaces_per_run: Option<usize>,
    max_jobs_per_run: Option<usize>,
    document_vault_root: Option<std::path::PathBuf>,
}

impl PurgeWorker {
    pub fn new(pool: SqlitePool, journal: PrivacyJournal, mode: PolicyMode) -> Self {
        Self {
            pool,
            journal,
            mode,
            hooks: HashMap::new(),
            max_surfaces_per_run: None,
            max_jobs_per_run: None,
            document_vault_root: None,
        }
    }

    /// Configure the local document vault root so temporary-room purges unlink
    /// zero-refcount SHA-256 blobs on disk post-commit before marking purged.
    pub fn with_document_vault_root(mut self, root_dir: std::path::PathBuf) -> Self {
        self.document_vault_root = Some(root_dir);
        self
    }

    /// Registers an optional surface purge hook (e.g., embeddings, caches,
    /// summaries, derived artifacts, replay payloads or fault-injection tests).
    pub fn with_surface_hook(
        mut self,
        surface: DeletionSurfaceKind,
        hook: Arc<dyn SurfacePurgeHook>,
    ) -> Self {
        self.hooks.insert(surface, hook);
        self
    }

    /// Bounds the number of surfaces executed per [`Self::run_once`] call
    /// (useful for deterministic mid-cleanup interruption & restart tests).
    pub fn with_max_surfaces_per_run(mut self, max_surfaces: usize) -> Self {
        self.max_surfaces_per_run = Some(max_surfaces);
        self
    }

    /// Bounds the maximum number of incomplete deletion jobs inspected per
    /// [`Self::run_once`] call so large backlogs drain in bounded ticks.
    pub fn with_max_jobs_per_run(mut self, max_jobs: usize) -> Self {
        self.max_jobs_per_run = Some(max_jobs);
        self
    }

    /// Executes one resumable sweep over incomplete deletion jobs
    /// (`queued`, `in_progress`, `failed`), honoring any configured per-run
    /// job and surface caps.
    pub async fn run_once(&self, now: &str) -> Result<PurgeBatchReport, DeletionJournalError> {
        // Fail closed if the independent journal has been tampered with.
        self.journal.verify_integrity().await?;
        let now_dt = validate_utc_timestamp(now, "now")?;
        let now_iso = format_utc(now_dt);

        if self.max_surfaces_per_run == Some(0) || self.max_jobs_per_run == Some(0) {
            return Ok(PurgeBatchReport::default());
        }

        // At most `max_surfaces_per_run` distinct jobs can have >= 1 surface
        // executed in one sweep, so bound SQL selection tightly.
        let effective_job_limit = match (self.max_jobs_per_run, self.max_surfaces_per_run) {
            (Some(jobs), Some(surfaces)) => Some(jobs.min(surfaces)),
            (Some(jobs), None) => Some(jobs),
            (None, Some(surfaces)) => Some(surfaces),
            (None, None) => None,
        };

        let job_rows = if let Some(limit) = effective_job_limit {
            let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
            sqlx::query(
                "SELECT deletion_id, owner_principal_id, target_kind, target_id_digest,
                        status, purge_target_seconds, revision, requested_at
                 FROM deletion_jobs
                 WHERE status IN ('queued', 'in_progress', 'failed')
                 ORDER BY requested_at ASC, deletion_id ASC
                 LIMIT ?",
            )
            .bind(sql_limit)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT deletion_id, owner_principal_id, target_kind, target_id_digest,
                        status, purge_target_seconds, revision, requested_at
                 FROM deletion_jobs
                 WHERE status IN ('queued', 'in_progress', 'failed')
                 ORDER BY requested_at ASC, deletion_id ASC",
            )
            .fetch_all(&self.pool)
            .await?
        };

        let mut report = PurgeBatchReport::default();
        let mut surfaces_executed_total: usize = 0;

        for row in job_rows {
            // Stop before mutating additional queued jobs once the per-run
            // surface budget is already exhausted.
            if let Some(limit) = self.max_surfaces_per_run {
                if surfaces_executed_total >= limit {
                    break;
                }
            }
            let deletion_id: String = row.try_get("deletion_id")?;
            let owner_principal_id: String = row.try_get("owner_principal_id")?;
            let target_kind = DeletionTargetKind::parse(&row.try_get::<String, _>("target_kind")?)?;
            let target_id_digest: String = row.try_get("target_id_digest")?;
            let initial_status = DeletionJobStatus::parse(&row.try_get::<String, _>("status")?)?;
            let purge_target_seconds =
                u64::try_from(row.try_get::<i64, _>("purge_target_seconds")?).map_err(|_| {
                    DeletionJournalError::CorruptData("invalid purge_target_seconds")
                })?;
            let mut revision = non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?;
            let requested_at: String = row.try_get("requested_at")?;

            // Guarantee a content-free tombstone exists in `privacy-journal.sqlite3`
            // even if the job was inserted directly by `MemoryStore::forget_memory`.
            self.ensure_journal_tombstone(
                &deletion_id,
                &owner_principal_id,
                target_kind,
                &target_id_digest,
                &now_iso,
            )
            .await?;

            // Transition queued/failed -> in_progress before executing pending surfaces.
            if matches!(
                initial_status,
                DeletionJobStatus::Queued | DeletionJobStatus::Failed
            ) {
                revision = revision.saturating_add(1);
                sqlx::query(
                    "UPDATE deletion_jobs
                     SET status = 'in_progress', revision = ?, updated_at = ?
                     WHERE deletion_id = ?",
                )
                .bind(checked_i64(revision, "revision overflow")?)
                .bind(&now_iso)
                .bind(&deletion_id)
                .execute(&self.pool)
                .await?;
            }

            let mut surfaces_map = load_surface_status_map(&self.pool, &deletion_id).await?;
            let mut processed_this_run = Vec::new();
            let mut job_failed_detail: Option<String> = None;

            for surface in DELETION_SURFACES {
                let current_status = surfaces_map
                    .get(&surface)
                    .copied()
                    .unwrap_or(DeletionSurfaceStatus::Pending);
                if current_status.is_terminal() {
                    continue;
                }
                if let Some(limit) = self.max_surfaces_per_run {
                    if surfaces_executed_total >= limit {
                        break;
                    }
                }

                let dependency_refs =
                    load_dependency_refs(&self.pool, target_kind, &target_id_digest, surface)
                        .await?;

                let exec_result = self
                    .execute_surface(
                        &deletion_id,
                        &owner_principal_id,
                        target_kind,
                        &target_id_digest,
                        surface,
                        &dependency_refs,
                        &now_iso,
                    )
                    .await;

                surfaces_executed_total = surfaces_executed_total.saturating_add(1);

                match exec_result {
                    Ok(new_surface_status) => {
                        let mut tx = begin_immediate(&self.pool).await?;
                        sqlx::query(
                            "UPDATE deletion_surface_progress
                             SET status = ?, updated_at = ?
                             WHERE deletion_id = ? AND surface = ?",
                        )
                        .bind(new_surface_status.as_str())
                        .bind(&now_iso)
                        .bind(&deletion_id)
                        .bind(surface.as_str())
                        .execute(&mut *tx)
                        .await?;

                        revision = revision.saturating_add(1);
                        sqlx::query(
                            "UPDATE deletion_jobs
                             SET status = 'in_progress', revision = ?, updated_at = ?
                             WHERE deletion_id = ?",
                        )
                        .bind(checked_i64(revision, "revision overflow")?)
                        .bind(&now_iso)
                        .bind(&deletion_id)
                        .execute(&mut *tx)
                        .await?;
                        tx.commit().await?;

                        surfaces_map.insert(surface, new_surface_status);
                        processed_this_run.push(surface);
                    }
                    Err(err_detail) => {
                        let mut tx = begin_immediate(&self.pool).await?;
                        sqlx::query(
                            "UPDATE deletion_surface_progress
                             SET status = 'failed', updated_at = ?
                             WHERE deletion_id = ? AND surface = ?",
                        )
                        .bind(&now_iso)
                        .bind(&deletion_id)
                        .bind(surface.as_str())
                        .execute(&mut *tx)
                        .await?;

                        revision = revision.saturating_add(1);
                        sqlx::query(
                            "UPDATE deletion_jobs
                             SET status = 'failed', revision = ?, updated_at = ?
                             WHERE deletion_id = ?",
                        )
                        .bind(checked_i64(revision, "revision overflow")?)
                        .bind(&now_iso)
                        .bind(&deletion_id)
                        .execute(&mut *tx)
                        .await?;
                        tx.commit().await?;

                        surfaces_map.insert(surface, DeletionSurfaceStatus::Failed);
                        job_failed_detail = Some(err_detail);
                        break;
                    }
                }
            }

            let all_terminal = DELETION_SURFACES
                .iter()
                .all(|s| surfaces_map.get(s).is_some_and(|st| st.is_terminal()));
            let completed_surface_count = DELETION_SURFACES
                .iter()
                .filter(|s| surfaces_map.get(s).is_some_and(|st| st.is_terminal()))
                .count() as u64;

            let (final_status, completed_at, elapsed_seconds, within_sla) = if job_failed_detail
                .is_some()
            {
                report.failed_jobs = report.failed_jobs.saturating_add(1);
                report.remaining_jobs = report.remaining_jobs.saturating_add(1);
                (DeletionJobStatus::Failed, None, None, false)
            } else if all_terminal {
                revision = revision.saturating_add(1);
                let mut tx = begin_immediate(&self.pool).await?;
                sqlx::query(
                    "UPDATE deletion_jobs
                     SET status = 'completed',
                         revision = ?,
                         updated_at = ?,
                         completed_at = ?
                     WHERE deletion_id = ?",
                )
                .bind(checked_i64(revision, "revision overflow")?)
                .bind(&now_iso)
                .bind(&now_iso)
                .bind(&deletion_id)
                .execute(&mut *tx)
                .await?;
                if target_kind == DeletionTargetKind::TemporaryRoom {
                    mark_temporary_room_tombstone_purged_tx(&mut tx, &target_id_digest, &now_iso)
                        .await?;
                }
                tx.commit().await?;

                let requested_dt = validate_utc_timestamp(&requested_at, "requested_at")?;
                let elapsed = (now_dt - requested_dt).num_seconds().max(0) as u64;
                let within_sla = elapsed <= purge_target_seconds;
                report.completed_jobs = report.completed_jobs.saturating_add(1);
                (
                    DeletionJobStatus::Completed,
                    Some(now_iso.clone()),
                    Some(elapsed),
                    within_sla,
                )
            } else {
                report.remaining_jobs = report.remaining_jobs.saturating_add(1);
                (DeletionJobStatus::InProgress, None, None, false)
            };

            let progressed_event = self
                .emit_deletion_progressed_event_if_room_known(
                    &deletion_id,
                    &owner_principal_id,
                    target_kind,
                    &target_id_digest,
                    final_status,
                    completed_surface_count,
                    DELETION_SURFACES.len() as u64,
                    revision,
                    &now_iso,
                    completed_at.as_deref(),
                )
                .await?;

            report.jobs.push(PurgeJobReport {
                deletion_id,
                target_kind,
                target_id_digest,
                status: final_status,
                surfaces_processed_this_run: processed_this_run,
                completed: all_terminal && job_failed_detail.is_none(),
                within_purge_sla: within_sla,
                elapsed_seconds,
                progressed_event,
                failure_detail: job_failed_detail,
            });
        }

        Ok(report)
    }

    async fn ensure_journal_tombstone(
        &self,
        deletion_id: &str,
        owner_principal_id: &str,
        target_kind: DeletionTargetKind,
        target_id_digest: &str,
        now_iso: &str,
    ) -> Result<(), DeletionJournalError> {
        let jkind = JournalTargetKind::from(target_kind);
        if self
            .journal
            .is_digest_tombstoned(jkind, target_id_digest)
            .await?
        {
            return Ok(());
        }
        let reason_code = match target_kind {
            DeletionTargetKind::SavedMemory => JournalReasonCode::UserForgotten,
            DeletionTargetKind::TemporaryRoom => JournalReasonCode::TemporaryRoomExpired,
            DeletionTargetKind::ServiceBinding => JournalReasonCode::ServiceRevoked,
            DeletionTargetKind::DerivedArtifact => JournalReasonCode::DerivedArtifactPurged,
        };
        let (policy_version, revocation_epoch) =
            read_owner_epochs(&self.pool, owner_principal_id).await?;
        self.journal
            .append_tombstone(AppendJournalEntryRequest {
                target_kind: jkind,
                target_id_digest: target_id_digest.to_owned(),
                owner_principal_digest: compute_resource_digest(owner_principal_id),
                deletion_id: Some(deletion_id.to_owned()),
                policy_version: policy_version.max(1),
                revocation_epoch,
                reason_code,
                recorded_at: now_iso.to_owned(),
            })
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_surface(
        &self,
        deletion_id: &str,
        owner_principal_id: &str,
        target_kind: DeletionTargetKind,
        target_id_digest: &str,
        surface: DeletionSurfaceKind,
        dependency_refs: &[String],
        now_iso: &str,
    ) -> Result<DeletionSurfaceStatus, String> {
        // First run built-in durable SQLite cleanup for this surface.
        match (target_kind, surface) {
            (DeletionTargetKind::SavedMemory, DeletionSurfaceKind::PrimaryStore) => {
                purge_saved_memory_primary_surface(&self.pool, target_id_digest, now_iso)
                    .await
                    .map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::SavedMemory, DeletionSurfaceKind::Fts5Index) => {
                purge_saved_memory_fts5_surface(&self.pool, target_id_digest)
                    .await
                    .map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::SavedMemory, DeletionSurfaceKind::Summaries) => {
                let mut set = HashSet::new();
                set.insert(target_id_digest.to_owned());
                let mut tx = begin_immediate(&self.pool)
                    .await
                    .map_err(|err| err.to_string())?;
                redact_removed_sources_in_store_tx(&mut tx, &set, now_iso)
                    .await
                    .map_err(|err| err.to_string())?;
                tx.commit().await.map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::SavedMemory, DeletionSurfaceKind::DerivedArtifacts) => {
                let mut set = HashSet::new();
                set.insert(target_id_digest.to_owned());
                let mut tx = begin_immediate(&self.pool)
                    .await
                    .map_err(|err| err.to_string())?;
                redact_removed_sources_in_store_tx(&mut tx, &set, now_iso)
                    .await
                    .map_err(|err| err.to_string())?;
                tx.commit().await.map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::SavedMemory, DeletionSurfaceKind::ReplayPayloads) => {
                purge_saved_memory_replay_payloads(&self.pool, target_id_digest)
                    .await
                    .map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::TemporaryRoom, DeletionSurfaceKind::PrimaryStore) => {
                purge_temporary_room_primary_surface(
                    &self.pool,
                    target_id_digest,
                    now_iso,
                    self.document_vault_root.as_deref(),
                )
                .await
                .map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::TemporaryRoom, DeletionSurfaceKind::Fts5Index) => {
                purge_temporary_room_fts5_surface(&self.pool, target_id_digest)
                    .await
                    .map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::TemporaryRoom, DeletionSurfaceKind::Summaries) => {
                purge_temporary_room_summaries_surface(&self.pool, target_id_digest)
                    .await
                    .map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::TemporaryRoom, DeletionSurfaceKind::DerivedArtifacts) => {
                purge_temporary_room_derived_artifacts_surface(&self.pool, target_id_digest)
                    .await
                    .map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::TemporaryRoom, DeletionSurfaceKind::ReplayPayloads) => {
                purge_temporary_room_replay_payloads_surface(&self.pool, target_id_digest, now_iso)
                    .await
                    .map_err(|err| err.to_string())?;
            }
            (DeletionTargetKind::ServiceBinding, DeletionSurfaceKind::PrimaryStore) => {
                purge_service_binding_primary_surface(&self.pool, target_id_digest, now_iso)
                    .await
                    .map_err(|err| err.to_string())?;
            }
            _ => {}
        }

        // Next invoke any registered hook for this surface (embeddings, caches,
        // summaries, derived artifacts, replay payloads, or test fault injection).
        if let Some(hook) = self.hooks.get(&surface) {
            let ctx = SurfacePurgeContext {
                deletion_id: deletion_id.to_owned(),
                target_kind,
                target_id_digest: target_id_digest.to_owned(),
                owner_principal_id: owner_principal_id.to_owned(),
                surface,
                dependency_refs: dependency_refs.to_vec(),
                now: now_iso.to_owned(),
            };
            return match hook.purge_surface(&ctx)? {
                SurfacePurgeOutcome::Purged => Ok(DeletionSurfaceStatus::Purged),
                SurfacePurgeOutcome::NotApplicable => Ok(DeletionSurfaceStatus::NotApplicable),
            };
        }

        if surface == DeletionSurfaceKind::Embeddings && dependency_refs.is_empty() {
            return Ok(DeletionSurfaceStatus::NotApplicable);
        }

        Ok(DeletionSurfaceStatus::Purged)
    }

    #[allow(clippy::too_many_arguments)]
    async fn emit_deletion_progressed_event_if_room_known(
        &self,
        deletion_id: &str,
        owner_principal_id: &str,
        target_kind: DeletionTargetKind,
        target_id_digest: &str,
        status: DeletionJobStatus,
        completed_surface_count: u64,
        total_surface_count: u64,
        revision: u64,
        updated_at: &str,
        completed_at: Option<&str>,
    ) -> Result<Option<PrivacyDurableEvent>, DeletionJournalError> {
        let maybe_room_id = resolve_room_id_for_deletion(
            &self.pool,
            owner_principal_id,
            target_kind,
            target_id_digest,
        )
        .await?;
        let Some(room_id) = maybe_room_id else {
            return Ok(None);
        };

        let mut tx = begin_immediate(&self.pool).await?;
        ensure_room_resource_row(&mut tx, &room_id, deletion_id, updated_at).await?;
        let (_room_rev, seq) = advance_room_head_tx(&mut tx, &room_id).await?;
        let event_id_str = derive_event_id(
            &room_id,
            seq,
            EVENT_DELETION_PROGRESSED,
            deletion_id,
            updated_at,
        );

        let payload = serde_json::json!({
            "deletion_id": deletion_id,
            "owner_principal_id": owner_principal_id,
            "target_kind": target_kind.as_str(),
            "target_id_digest": target_id_digest,
            "status": status.as_str(),
            "completed_surface_count": completed_surface_count,
            "total_surface_count": total_surface_count,
            "revision": revision.max(1),
            "updated_at": updated_at,
            "completed_at": completed_at,
        });
        let payload_json = serde_json::to_string(&payload).map_err(|_| {
            DeletionJournalError::CorruptData("failed to serialize deletion.progressed payload")
        })?;

        let event_id = EventId::parse(event_id_str.clone())
            .map_err(|_| DeletionJournalError::CorruptData("derived event_id invalid"))?;
        let _validated = NewEvent::new(
            event_id,
            EVENT_DELETION_PROGRESSED,
            &payload_json,
            updated_at,
        )
        .map_err(|_| {
            DeletionJournalError::CorruptData("deletion.progressed failed contract validation")
        })?;

        sqlx::query(
            "INSERT INTO durable_events (
                 event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
                 cause_kind, actor_principal_id, occurred_at, payload_json
             ) VALUES (?, ?, ?, ?, ?, ?, 'system', ?, ?, ?)",
        )
        .bind(&event_id_str)
        .bind(room_id.as_str())
        .bind(seq)
        .bind(EVENT_DELETION_PROGRESSED)
        .bind(deletion_id)
        .bind(checked_i64(revision.max(1), "revision overflow")?)
        .bind(owner_principal_id)
        .bind(updated_at)
        .bind(&payload_json)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let disclosure_store =
            crate::disclosures::DisclosureStore::new(self.pool.clone(), self.mode);
        let (_, _, events, _) = disclosure_store
            .replay_room_events(&room_id, seq.saturating_sub(1), 16)
            .await
            .map_err(|_| DeletionJournalError::CorruptData("failed to load deletion event"))?;
        Ok(events.into_iter().find(|evt| evt.room_sequence() == seq))
    }
}

// ============================================================================
// Retained Brief / Snapshot deleted-source redaction (R014, R015)
// ============================================================================

/// Rewrites removed memory source references inside a retained Brief or
/// snapshot JSON payload into opaque `deleted` references without
/// reconstructing content and without deleting the retained Brief itself.
///
/// Returns the number of citation/evidence references redacted.
pub fn redact_removed_sources_in_brief(
    brief: &mut serde_json::Value,
    removed_target_digests: &HashSet<String>,
    now: &str,
) -> usize {
    if removed_target_digests.is_empty() {
        return 0;
    }
    redact_brief_node(brief, removed_target_digests, now)
}

fn redact_brief_node(
    node: &mut serde_json::Value,
    removed_digests: &HashSet<String>,
    now: &str,
) -> usize {
    let mut redacted = 0_usize;
    match node {
        serde_json::Value::Object(map) => {
            // Case 1: Single `memory_citation` object on an EvidenceItem or section.
            let single_match = map
                .get("memory_citation")
                .and_then(|v| v.as_object())
                .and_then(|obj| {
                    let mem_id = obj.get("memory_id")?.as_str()?;
                    let digest = compute_resource_digest(mem_id);
                    if !removed_digests.contains(&digest) {
                        return None;
                    }
                    let cit_id = obj
                        .get("citation_id")
                        .and_then(|v| v.as_str())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("cit_{mem_id}"));
                    Some((cit_id, mem_id.to_owned()))
                });

            if let Some((citation_id, memory_id)) = single_match {
                let opaque = deleted_citation_json(&citation_id, &memory_id, now);
                map.insert("visibility".to_owned(), serde_json::json!("deleted"));
                map.insert(
                    "redacted_reason".to_owned(),
                    serde_json::json!(DELETED_CITATION_REASON),
                );
                map.insert("memory_citation".to_owned(), opaque);
                scrub_evidence_item_fields(map);
                redacted += 1;
            }

            // Case 2: `memory_citations` array on a Contribution or Brief.
            if let Some(serde_json::Value::Array(items)) = map.get_mut("memory_citations") {
                for item in items.iter_mut() {
                    let matched = item.as_object().and_then(|obj| {
                        let mem_id = obj.get("memory_id")?.as_str()?;
                        if !removed_digests.contains(&compute_resource_digest(mem_id)) {
                            return None;
                        }
                        let cit_id = obj
                            .get("citation_id")
                            .and_then(|v| v.as_str())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| format!("cit_{mem_id}"));
                        Some((cit_id, mem_id.to_owned()))
                    });
                    if let Some((citation_id, memory_id)) = matched {
                        *item = deleted_citation_json(&citation_id, &memory_id, now);
                        redacted += 1;
                    }
                }
            }

            // Case 3: Direct memory reference object without nested `memory_citation`.
            let direct_match = map
                .get("memory_id")
                .and_then(|v| v.as_str())
                .filter(|mem_id| removed_digests.contains(&compute_resource_digest(mem_id)))
                .map(ToOwned::to_owned);
            if let Some(memory_id) = direct_match {
                let already_redacted = map.get("visibility").and_then(|v| v.as_str())
                    == Some("deleted")
                    && map.get("subject").is_none_or(|v| v.is_null())
                    && map.get("excerpt").is_none_or(|v| v.is_null())
                    && map.get("content").is_none_or(|v| v.is_null());
                if !already_redacted {
                    let cit_id = map
                        .get("citation_id")
                        .and_then(|v| v.as_str())
                        .map(ToOwned::to_owned);
                    if let Some(citation_id) = cit_id {
                        *node = deleted_citation_json(&citation_id, &memory_id, now);
                    } else {
                        map.insert("visibility".to_owned(), serde_json::json!("deleted"));
                        map.insert(
                            "redacted_reason".to_owned(),
                            serde_json::json!(DELETED_CITATION_REASON),
                        );
                        scrub_evidence_item_fields(map);
                    }
                    redacted += 1;
                    return redacted;
                }
            }

            // Recurse into child fields (excluding already-rewritten citation keys).
            let child_keys: Vec<String> = map
                .keys()
                .filter(|k| k.as_str() != "memory_citation" && k.as_str() != "memory_citations")
                .cloned()
                .collect();
            for key in child_keys {
                if let Some(child) = map.get_mut(&key) {
                    redacted += redact_brief_node(child, removed_digests, now);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                redacted += redact_brief_node(item, removed_digests, now);
            }
        }
        _ => {}
    }
    redacted
}

fn deleted_citation_json(citation_id: &str, memory_id: &str, now: &str) -> serde_json::Value {
    serde_json::json!({
        "citation_id": citation_id,
        "memory_id": memory_id,
        "visibility": "deleted",
        "version": 1,
        "scope": serde_json::Value::Null,
        "owner_principal_id": serde_json::Value::Null,
        "subject": serde_json::Value::Null,
        "excerpt": serde_json::Value::Null,
        "origin_evidence_ref": serde_json::Value::Null,
        "confirmation_status": serde_json::Value::Null,
        "display_label": DELETED_CITATION_LABEL,
        "redacted_reason": DELETED_CITATION_REASON,
        "recorded_at": serde_json::Value::Null,
        "recalled_at": now,
    })
}

fn scrub_evidence_item_fields(map: &mut serde_json::Map<String, serde_json::Value>) {
    for field in ["label", "title", "display_label"] {
        if map.contains_key(field) {
            map.insert(field.to_owned(), serde_json::json!(DELETED_CITATION_LABEL));
        }
    }
    for field in ["summary", "excerpt", "subject", "content"] {
        if map.contains_key(field) {
            map.insert(field.to_owned(), serde_json::json!(DELETED_CITATION_REASON));
        }
    }
}

// ============================================================================
// Internal SQL helpers for cross-surface purge & reconciliation
// ============================================================================

async fn begin_immediate(
    pool: &SqlitePool,
) -> Result<sqlx::Transaction<'_, sqlx::Sqlite>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("ROLLBACK").execute(&mut *tx).await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *tx).await?;
    Ok(tx)
}

async fn read_owner_epochs(
    pool: &SqlitePool,
    owner_principal_id: &str,
) -> Result<(u64, u64), DeletionJournalError> {
    let row = sqlx::query(
        "SELECT policy_version, revocation_epoch
         FROM privacy_policy_epochs
         WHERE owner_principal_id = ?",
    )
    .bind(owner_principal_id)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => Ok((
            non_neg_u64(
                row.try_get::<i64, _>("policy_version")?,
                "invalid policy_version",
            )?,
            non_neg_u64(
                row.try_get::<i64, _>("revocation_epoch")?,
                "invalid revocation_epoch",
            )?,
        )),
        None => Ok((1, 0)),
    }
}

async fn bump_owner_policy_and_revocation_epoch(
    conn: &mut SqliteConnection,
    owner_principal_id: &str,
    now_iso: &str,
) -> Result<(u64, u64), DeletionJournalError> {
    let row = sqlx::query(
        "SELECT policy_version, revocation_epoch
         FROM privacy_policy_epochs
         WHERE owner_principal_id = ?",
    )
    .bind(owner_principal_id)
    .fetch_optional(&mut *conn)
    .await?;

    match row {
        Some(row) => {
            let pv = non_neg_u64(
                row.try_get::<i64, _>("policy_version")?,
                "invalid policy_version",
            )?;
            let re = non_neg_u64(
                row.try_get::<i64, _>("revocation_epoch")?,
                "invalid revocation_epoch",
            )?;
            let next_pv = pv.saturating_add(1);
            let next_re = re.saturating_add(1);
            sqlx::query(
                "UPDATE privacy_policy_epochs
                 SET policy_version = ?, revocation_epoch = ?, updated_at = ?
                 WHERE owner_principal_id = ?",
            )
            .bind(checked_i64(next_pv, "policy_version overflow")?)
            .bind(checked_i64(next_re, "revocation_epoch overflow")?)
            .bind(now_iso)
            .bind(owner_principal_id)
            .execute(&mut *conn)
            .await?;
            Ok((next_pv, next_re))
        }
        None => {
            sqlx::query(
                "INSERT INTO privacy_policy_epochs (
                     owner_principal_id, policy_version, revocation_epoch, updated_at
                 ) VALUES (?, 2, 2, ?)",
            )
            .bind(owner_principal_id)
            .bind(now_iso)
            .execute(&mut *conn)
            .await?;
            Ok((2, 2))
        }
    }
}

async fn allocate_unique_deletion_id(
    conn: &mut SqliteConnection,
    owner_principal_id: &str,
    target_digest: &str,
    now_iso: &str,
) -> Result<String, DeletionJournalError> {
    for attempt in 0_u64..1_024 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:deletion-job-id:v1\0");
        hasher.update(owner_principal_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(target_digest.as_bytes());
        hasher.update(b"\0");
        hasher.update(now_iso.as_bytes());
        hasher.update(b"\0");
        hasher.update(attempt.to_be_bytes());
        let candidate = format!("del_{}", &encode_hex(&hasher.finalize())[..20]);
        let exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM deletion_jobs WHERE deletion_id = ?")
                .bind(&candidate)
                .fetch_one(&mut *conn)
                .await?;
        if exists == 0 {
            return Ok(candidate);
        }
    }
    Err(DeletionJournalError::CorruptData(
        "unable to allocate unique deletion_id",
    ))
}

async fn load_surface_progress(
    conn: &mut SqliteConnection,
    deletion_id: &str,
) -> Result<Vec<DeletionSurfaceProgressRecord>, DeletionJournalError> {
    let rows = sqlx::query(
        "SELECT surface, status, updated_at
         FROM deletion_surface_progress
         WHERE deletion_id = ?",
    )
    .bind(deletion_id)
    .fetch_all(&mut *conn)
    .await?;

    let mut by_surface: BTreeMap<DeletionSurfaceKind, DeletionSurfaceProgressRecord> =
        BTreeMap::new();
    for row in rows {
        let surface_str: String = row.try_get("surface")?;
        let surface = DeletionSurfaceKind::parse(&surface_str)?;
        let status_str: String = row.try_get("status")?;
        let _ = DeletionSurfaceStatus::parse(&status_str)?;
        let updated_at: String = row.try_get("updated_at")?;
        by_surface.insert(
            surface,
            DeletionSurfaceProgressRecord {
                surface: surface_str,
                status: status_str,
                updated_at,
            },
        );
    }

    let mut ordered = Vec::with_capacity(DELETION_SURFACES.len());
    for surface in DELETION_SURFACES {
        if let Some(rec) = by_surface.remove(&surface) {
            ordered.push(rec);
        }
    }
    Ok(ordered)
}

async fn load_deletion_record_tx(
    conn: &mut SqliteConnection,
    deletion_id: &str,
) -> Result<DeletionStatusRecord, DeletionJournalError> {
    let row = sqlx::query(
        "SELECT deletion_id, owner_principal_id, target_kind, target_id_digest,
                status, immediately_unavailable, conversation_history_unaffected,
                purge_target_seconds, backup_retention_days, backup_retention_notice,
                revision, requested_at, completed_at
         FROM deletion_jobs
         WHERE deletion_id = ?",
    )
    .bind(deletion_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DeletionJournalError::NotFound)?;

    let surfaces = load_surface_progress(&mut *conn, deletion_id).await?;
    Ok(DeletionStatusRecord {
        deletion_id: row.try_get("deletion_id")?,
        owner_principal_id: row.try_get("owner_principal_id")?,
        target_kind: DeletionTargetKind::parse(&row.try_get::<String, _>("target_kind")?)?,
        target_id_digest: row.try_get("target_id_digest")?,
        status: DeletionJobStatus::parse(&row.try_get::<String, _>("status")?)?,
        immediately_unavailable: row.try_get::<i64, _>("immediately_unavailable")? != 0,
        conversation_history_unaffected: row
            .try_get::<i64, _>("conversation_history_unaffected")?
            != 0,
        surfaces,
        purge_target_seconds: u32::try_from(row.try_get::<i64, _>("purge_target_seconds")?)
            .map_err(|_| DeletionJournalError::CorruptData("invalid purge_target_seconds"))?,
        backup_retention_days: u32::try_from(row.try_get::<i64, _>("backup_retention_days")?)
            .map_err(|_| DeletionJournalError::CorruptData("invalid backup_retention_days"))?,
        backup_retention_notice: row.try_get("backup_retention_notice")?,
        revision: non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?,
        requested_at: row.try_get("requested_at")?,
        completed_at: row.try_get("completed_at")?,
    })
}

async fn load_surface_status_map(
    pool: &SqlitePool,
    deletion_id: &str,
) -> Result<HashMap<DeletionSurfaceKind, DeletionSurfaceStatus>, DeletionJournalError> {
    let rows =
        sqlx::query("SELECT surface, status FROM deletion_surface_progress WHERE deletion_id = ?")
            .bind(deletion_id)
            .fetch_all(pool)
            .await?;
    let mut map = HashMap::with_capacity(rows.len());
    for row in rows {
        let surface = DeletionSurfaceKind::parse(&row.try_get::<String, _>("surface")?)?;
        let status = DeletionSurfaceStatus::parse(&row.try_get::<String, _>("status")?)?;
        map.insert(surface, status);
    }
    Ok(map)
}

async fn load_dependency_refs(
    pool: &SqlitePool,
    source_kind: DeletionTargetKind,
    source_id_digest: &str,
    surface: DeletionSurfaceKind,
) -> Result<Vec<String>, DeletionJournalError> {
    let refs: Vec<String> = sqlx::query_scalar(
        "SELECT derivative_ref
         FROM deletion_dependency_links
         WHERE source_kind = ?
           AND source_id_digest = ?
           AND derivative_surface = ?
         ORDER BY derivative_ref ASC",
    )
    .bind(source_kind.as_str())
    .bind(source_id_digest)
    .bind(surface.as_str())
    .fetch_all(pool)
    .await?;
    Ok(refs)
}

async fn find_memory_ids_for_digest(
    conn: &mut SqliteConnection,
    target_id_digest: &str,
) -> Result<Vec<(i64, String, String, String, u64, u64)>, DeletionJournalError> {
    let rows = sqlx::query(
        "SELECT memory_rowid, memory_id, owner_principal_id, status, revision, policy_version
         FROM memories",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for row in rows {
        let memory_id: String = row.try_get("memory_id")?;
        if compute_resource_digest(&memory_id) == target_id_digest {
            out.push((
                row.try_get::<i64, _>("memory_rowid")?,
                memory_id,
                row.try_get("owner_principal_id")?,
                row.try_get("status")?,
                non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?,
                non_neg_u64(
                    row.try_get::<i64, _>("policy_version")?,
                    "invalid policy_version",
                )?,
            ));
        }
    }
    Ok(out)
}

async fn find_room_ids_for_digest(
    conn: &mut SqliteConnection,
    target_id_digest: &str,
) -> Result<Vec<String>, DeletionJournalError> {
    let room_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM rooms")
        .fetch_all(&mut *conn)
        .await?;
    Ok(room_ids
        .into_iter()
        .filter(|id| compute_resource_digest(id) == target_id_digest)
        .collect())
}

async fn purge_saved_memory_primary_surface(
    pool: &SqlitePool,
    target_id_digest: &str,
    now_iso: &str,
) -> Result<(), DeletionJournalError> {
    let mut tx = begin_immediate(pool).await?;
    let matches = find_memory_ids_for_digest(&mut tx, target_id_digest).await?;
    for (_, memory_id, owner_id, status, revision, policy_version) in matches {
        if status != "forgotten" {
            sqlx::query(
                "UPDATE memories
                 SET subject = '[forgotten]',
                     content = '[forgotten]',
                     visibility = 'deleted',
                     status = 'forgotten',
                     excluded_from_recall = 1,
                     revision = ?,
                     policy_version = ?,
                     updated_at = ?,
                     updated_by_principal_id = ?
                 WHERE memory_id = ?",
            )
            .bind(checked_i64(
                revision.saturating_add(1),
                "revision overflow",
            )?)
            .bind(checked_i64(
                policy_version.saturating_add(1),
                "policy_version overflow",
            )?)
            .bind(now_iso)
            .bind(&owner_id)
            .bind(&memory_id)
            .execute(&mut *tx)
            .await?;
        }
        // Remove accepted suggestions that duplicated this memory's subject/content.
        sqlx::query("DELETE FROM memory_suggestions WHERE created_memory_id = ?")
            .bind(&memory_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn purge_saved_memory_fts5_surface(
    pool: &SqlitePool,
    target_id_digest: &str,
) -> Result<(), DeletionJournalError> {
    let mut tx = begin_immediate(pool).await?;
    let matches = find_memory_ids_for_digest(&mut tx, target_id_digest).await?;
    let mut needs_rebuild = false;
    for (rowid, _, _, _, _, _) in matches {
        let stale: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories_fts WHERE rowid = ?")
            .bind(rowid)
            .fetch_one(&mut *tx)
            .await?;
        if stale > 0 {
            needs_rebuild = true;
            break;
        }
    }
    if needs_rebuild {
        sqlx::query("INSERT INTO memories_fts(memories_fts) VALUES ('delete-all')")
            .execute(&mut *tx)
            .await?;
        let live_rows = sqlx::query(
            "SELECT memory_rowid, memory_id, subject, content
             FROM memories
             WHERE status NOT IN ('forgetting', 'forgotten')
             ORDER BY memory_rowid ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        for row in live_rows {
            let rowid: i64 = row.try_get("memory_rowid")?;
            let memory_id: String = row.try_get("memory_id")?;
            if compute_resource_digest(&memory_id) == target_id_digest {
                continue;
            }
            let subject: String = row.try_get("subject")?;
            let content: String = row.try_get("content")?;
            sqlx::query("INSERT INTO memories_fts (rowid, subject, content) VALUES (?, ?, ?)")
                .bind(rowid)
                .bind(&subject)
                .bind(&content)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn redact_removed_sources_in_store_tx(
    conn: &mut SqliteConnection,
    removed_digests: &HashSet<String>,
    now_iso: &str,
) -> Result<u64, DeletionJournalError> {
    let mut total_redacted: u64 = 0;

    // 1. Retained Briefs & snapshots in `room_snapshots`.
    let snap_rows = sqlx::query("SELECT room_id, snapshot_json FROM room_snapshots")
        .fetch_all(&mut *conn)
        .await?;
    for row in snap_rows {
        let room_id: String = row.try_get("room_id")?;
        let raw_json: String = row.try_get("snapshot_json")?;
        if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&raw_json) {
            let count = redact_removed_sources_in_brief(&mut parsed, removed_digests, now_iso);
            if count > 0 {
                let serialized = serde_json::to_string(&parsed).map_err(|_| {
                    DeletionJournalError::CorruptData("failed to serialize redacted snapshot")
                })?;
                sqlx::query(
                    "UPDATE room_snapshots SET snapshot_json = ?, updated_at = ? WHERE room_id = ?",
                )
                .bind(&serialized)
                .bind(now_iso)
                .bind(&room_id)
                .execute(&mut *conn)
                .await?;
                total_redacted = total_redacted.saturating_add(count as u64);
            }
        }
    }

    // 2. Derived artifact states in `resource_states`.
    let res_rows = sqlx::query("SELECT resource_id, state_json FROM resource_states")
        .fetch_all(&mut *conn)
        .await?;
    for row in res_rows {
        let resource_id: String = row.try_get("resource_id")?;
        let raw_json: String = row.try_get("state_json")?;
        if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&raw_json) {
            let count = redact_removed_sources_in_brief(&mut parsed, removed_digests, now_iso);
            if count > 0 {
                let serialized = serde_json::to_string(&parsed).map_err(|_| {
                    DeletionJournalError::CorruptData("failed to serialize redacted resource state")
                })?;
                sqlx::query(
                    "UPDATE resource_states SET state_json = ?, updated_at = ? WHERE resource_id = ?",
                )
                .bind(&serialized)
                .bind(now_iso)
                .bind(&resource_id)
                .execute(&mut *conn)
                .await?;
                total_redacted = total_redacted.saturating_add(count as u64);
            }
        }
    }

    Ok(total_redacted)
}

async fn purge_saved_memory_replay_payloads(
    pool: &SqlitePool,
    target_id_digest: &str,
) -> Result<(), DeletionJournalError> {
    let mut tx = begin_immediate(pool).await?;
    let matches = find_memory_ids_for_digest(&mut tx, target_id_digest).await?;
    let memory_ids: HashSet<String> = matches.into_iter().map(|(_, id, _, _, _, _)| id).collect();
    if memory_ids.is_empty() {
        tx.commit().await?;
        return Ok(());
    }

    // Redact any durable_events payload referencing the forgotten memory while
    // preserving room_sequence continuity and valid JSON object shape.
    let event_rows =
        sqlx::query("SELECT event_id, entity_id, event_type, payload_json FROM durable_events")
            .fetch_all(&mut *tx)
            .await?;

    for row in event_rows {
        let event_id: String = row.try_get("event_id")?;
        let entity_id: String = row.try_get("entity_id")?;
        let event_type: String = row.try_get("event_type")?;
        let payload_json: String = row.try_get("payload_json")?;

        let references_memory = memory_ids.contains(&entity_id)
            || memory_ids.iter().any(|id| payload_json.contains(id));
        if !references_memory {
            continue;
        }

        // Preserve metadata-only `memory.updated` and `deletion.progressed` events,
        // scrubbing any non-metadata replay payload fields if present.
        if event_type == EVENT_DELETION_PROGRESSED {
            continue;
        }

        if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&payload_json) {
            let changed = value
                .as_object_mut()
                .map(redact_replay_payload_object_in_place)
                .unwrap_or(false);
            if changed {
                let updated_json = serde_json::to_string(&value).map_err(|_| {
                    DeletionJournalError::CorruptData("failed to serialize redacted replay event")
                })?;
                sqlx::query("UPDATE durable_events SET payload_json = ? WHERE event_id = ?")
                    .bind(&updated_json)
                    .bind(&event_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }

    for memory_id in &memory_ids {
        sqlx::query("DELETE FROM idempotency_records WHERE resource_id = ?")
            .bind(memory_id)
            .execute(&mut *tx)
            .await?;
    }

    tx.commit().await?;
    Ok(())
}

async fn drain_document_blob_gc_queue(
    pool: &SqlitePool,
    document_vault_root: Option<&std::path::Path>,
    missing_root_detail: &'static str,
) -> Result<(), DeletionJournalError> {
    let has_queue: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'document_blob_gc_queue'",
    )
    .fetch_one(pool)
    .await?;
    if has_queue == 0 {
        return Ok(());
    }
    let pending: Vec<String> = sqlx::query_scalar(
        "SELECT sha256 FROM document_blob_gc_queue ORDER BY enqueued_at ASC, sha256 ASC",
    )
    .fetch_all(pool)
    .await?;
    if pending.is_empty() {
        return Ok(());
    }
    let Some(root) = document_vault_root else {
        return Err(DeletionJournalError::Validation(DeletionValidationError {
            field: "document_vault_root",
            code: "missing_vault_root",
            detail: missing_root_detail,
        }));
    };
    for sha in pending {
        let mut tx = begin_immediate(pool).await?;
        let live_refs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM document_blobs WHERE sha256 = ?1")
                .bind(&sha)
                .fetch_one(&mut *tx)
                .await?;
        if live_refs == 0 {
            crate::documents::unlink_blob_nofollow(root, &sha).map_err(|err| {
                DeletionJournalError::IntegrityViolation(format!(
                    "failed to unlink document blob {sha}: {err}"
                ))
            })?;
        }
        sqlx::query("DELETE FROM document_blob_gc_queue WHERE sha256 = ?1")
            .bind(&sha)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    Ok(())
}

async fn purge_temporary_room_primary_surface(
    pool: &SqlitePool,
    target_id_digest: &str,
    now_iso: &str,
    document_vault_root: Option<&std::path::Path>,
) -> Result<(), DeletionJournalError> {
    let mut tx = begin_immediate(pool).await?;
    let room_ids = find_room_ids_for_digest(&mut tx, target_id_digest).await?;
    for room_id in room_ids {
        purge_temporary_room_primary_tx(&mut tx, &room_id, now_iso).await?;
    }
    tx.commit().await?;
    drain_document_blob_gc_queue(
        pool,
        document_vault_root,
        "unreferenced document blobs require PurgeWorker::with_document_vault_root",
    )
    .await?;
    Ok(())
}

async fn purge_temporary_room_primary_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    now_iso: &str,
) -> Result<(), DeletionJournalError> {
    sqlx::query("DELETE FROM room_drafts WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_read_states WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_pins WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_handoffs WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    loop {
        let affected = sqlx::query(
            "DELETE FROM room_bot_runs
             WHERE room_id = ?
               AND run_id NOT IN (
                   SELECT parent_run_id FROM room_bot_runs
                   WHERE room_id = ? AND parent_run_id IS NOT NULL
               )",
        )
        .bind(room_id)
        .bind(room_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if affected == 0 {
            break;
        }
    }

    sqlx::query("DELETE FROM room_turns WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    loop {
        let affected = sqlx::query(
            "DELETE FROM room_messages
             WHERE room_id = ?
               AND contribution_id NOT IN (
                   SELECT parent_contribution_id FROM room_messages
                   WHERE room_id = ? AND parent_contribution_id IS NOT NULL
               )
               AND contribution_id NOT IN (
                   SELECT root_contribution_id FROM room_messages
                   WHERE room_id = ? AND root_contribution_id IS NOT NULL
               )",
        )
        .bind(room_id)
        .bind(room_id)
        .bind(room_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if affected == 0 {
            break;
        }
    }

    sqlx::query("DELETE FROM room_invitations WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    let has_documents_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'documents'",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_documents_table > 0 {
        let gc_shas = crate::documents::purge_room_document_rows_tx(conn, room_id).await?;
        if !gc_shas.is_empty() {
            let has_gc_queue: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'document_blob_gc_queue'",
            )
            .fetch_one(&mut *conn)
            .await?;
            if has_gc_queue > 0 {
                for sha in gc_shas {
                    sqlx::query(
                        "INSERT OR IGNORE INTO document_blob_gc_queue (sha256, enqueued_at)
                         VALUES (?1, ?2)",
                    )
                    .bind(&sha)
                    .bind(now_iso)
                    .execute(&mut *conn)
                    .await?;
                }
            }
        }
    }

    // Scrub any room-scoped memories attached to the expired temporary room.
    let room_mems = sqlx::query(
        "SELECT memory_id, owner_principal_id, revision, policy_version
         FROM memories
         WHERE room_id = ? AND status NOT IN ('forgetting', 'forgotten')",
    )
    .bind(room_id)
    .fetch_all(&mut *conn)
    .await?;
    for row in room_mems {
        let mem_id: String = row.try_get("memory_id")?;
        let owner_id: String = row.try_get("owner_principal_id")?;
        let rev = non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?;
        let pv = non_neg_u64(
            row.try_get::<i64, _>("policy_version")?,
            "invalid policy_version",
        )?;
        sqlx::query(
            "UPDATE memories
             SET subject = '[forgotten]',
                 content = '[forgotten]',
                 visibility = 'deleted',
                 status = 'forgotten',
                 excluded_from_recall = 1,
                 revision = ?,
                 policy_version = ?,
                 updated_at = ?,
                 updated_by_principal_id = ?
             WHERE memory_id = ?",
        )
        .bind(checked_i64(rev.saturating_add(1), "revision overflow")?)
        .bind(checked_i64(
            pv.saturating_add(1),
            "policy_version overflow",
        )?)
        .bind(now_iso)
        .bind(&owner_id)
        .bind(&mem_id)
        .execute(&mut *conn)
        .await?;
    }

    Ok(())
}

async fn purge_temporary_room_fts5_surface(
    pool: &SqlitePool,
    target_id_digest: &str,
) -> Result<(), DeletionJournalError> {
    let mut tx = begin_immediate(pool).await?;
    let room_ids = find_room_ids_for_digest(&mut tx, target_id_digest).await?;
    for room_id in room_ids {
        // Deleting room_search_documents fires FTS5 delete triggers.
        sqlx::query("DELETE FROM room_search_documents WHERE room_id = ?")
            .bind(&room_id)
            .execute(&mut *tx)
            .await?;
        let has_chunks_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'document_chunks'",
        )
        .fetch_one(&mut *tx)
        .await?;
        if has_chunks_table > 0 {
            crate::document_search::delete_room_document_chunks_tx(&mut tx, &room_id).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn purge_temporary_room_summaries_surface(
    pool: &SqlitePool,
    target_id_digest: &str,
) -> Result<(), DeletionJournalError> {
    let mut tx = begin_immediate(pool).await?;
    let room_ids = find_room_ids_for_digest(&mut tx, target_id_digest).await?;
    for room_id in room_ids {
        sqlx::query("DELETE FROM room_rebrief_links WHERE room_id = ?")
            .bind(&room_id)
            .execute(&mut *tx)
            .await?;
        loop {
            let affected = sqlx::query(
                "DELETE FROM room_mandate_versions
                 WHERE room_id = ?
                   AND artifact_id NOT IN (
                       SELECT supersedes_artifact_id FROM room_mandate_versions
                       WHERE room_id = ? AND supersedes_artifact_id IS NOT NULL
                   )",
            )
            .bind(&room_id)
            .bind(&room_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if affected == 0 {
                break;
            }
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn purge_temporary_room_derived_artifacts_surface(
    pool: &SqlitePool,
    target_id_digest: &str,
) -> Result<(), DeletionJournalError> {
    let mut tx = begin_immediate(pool).await?;
    let room_ids = find_room_ids_for_digest(&mut tx, target_id_digest).await?;
    for room_id in room_ids {
        sqlx::query("DELETE FROM room_snapshots WHERE room_id = ?")
            .bind(&room_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM resource_states WHERE room_id = ?")
            .bind(&room_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn purge_temporary_room_replay_payloads_surface(
    pool: &SqlitePool,
    target_id_digest: &str,
    now_iso: &str,
) -> Result<(), DeletionJournalError> {
    let mut tx = begin_immediate(pool).await?;
    let room_ids = find_room_ids_for_digest(&mut tx, target_id_digest).await?;
    for room_id in room_ids {
        purge_temporary_room_replay_tx(&mut tx, &room_id, now_iso).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn purge_temporary_room_replay_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    now_iso: &str,
) -> Result<(), DeletionJournalError> {
    sqlx::query("DELETE FROM idempotency_records WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    // Redact replay payloads in durable_events for the expired temporary room
    // using the strict closed-schema RedactedDeletionTombstone while retaining
    // content-free tombstone/progress events.
    let redacted_payload = serde_json::to_string(&RedactedDeletionTombstone {
        redacted_for_deletion: true,
        room_id_digest: compute_resource_digest(room_id),
        purged_at: now_iso.to_owned(),
    })
    .map_err(|_| {
        DeletionJournalError::CorruptData("failed to serialize temporary room redaction tombstone")
    })?;

    sqlx::query(
        "UPDATE durable_events
         SET payload_json = ?
         WHERE room_id = ?
           AND event_type NOT IN ('room.expired', 'deletion.progressed')",
    )
    .bind(&redacted_payload)
    .bind(room_id)
    .execute(&mut *conn)
    .await?;

    // Synchronize durable_event_retention_floors with the retained event range
    // whenever room_mutation_heads tracks this room.
    sqlx::query(
        "INSERT INTO durable_event_retention_floors (room_id, first_retained_sequence)
         SELECT
             heads.room_id,
             COALESCE(
                 (SELECT MIN(room_sequence) FROM durable_events WHERE room_id = heads.room_id),
                 heads.last_event_sequence + 1
             )
         FROM room_mutation_heads AS heads
         WHERE heads.room_id = ?
         ON CONFLICT(room_id) DO UPDATE
         SET first_retained_sequence = excluded.first_retained_sequence",
    )
    .bind(room_id)
    .execute(&mut *conn)
    .await?;

    Ok(())
}

async fn purge_temporary_room_all_surfaces_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    expired_at: &str,
    now_iso: &str,
) -> Result<(), DeletionJournalError> {
    purge_temporary_room_primary_tx(conn, room_id, now_iso).await?;
    sqlx::query("DELETE FROM room_search_documents WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_rebrief_links WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    loop {
        let affected = sqlx::query(
            "DELETE FROM room_mandate_versions
             WHERE room_id = ?
               AND artifact_id NOT IN (
                   SELECT supersedes_artifact_id FROM room_mandate_versions
                   WHERE room_id = ? AND supersedes_artifact_id IS NOT NULL
               )",
        )
        .bind(room_id)
        .bind(room_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if affected == 0 {
            break;
        }
    }
    sqlx::query("DELETE FROM room_snapshots WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM resource_states WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    purge_temporary_room_replay_tx(conn, room_id, now_iso).await?;

    sqlx::query(
        "INSERT OR IGNORE INTO room_tombstones (room_id, expired_at, purged_at, policy_reason)
         VALUES (?, ?, ?, ?)",
    )
    .bind(room_id)
    .bind(expired_at)
    .bind(now_iso)
    .bind(EXPIRED_ROOM_POLICY_REASON)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE room_tombstones SET purged_at = COALESCE(purged_at, ?) WHERE room_id = ?")
        .bind(now_iso)
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    Ok(())
}

async fn mark_temporary_room_tombstone_purged_tx(
    conn: &mut SqliteConnection,
    target_id_digest: &str,
    now_iso: &str,
) -> Result<(), DeletionJournalError> {
    let room_ids = find_room_ids_for_digest(conn, target_id_digest).await?;
    for room_id in room_ids {
        sqlx::query(
            "UPDATE room_tombstones SET purged_at = COALESCE(purged_at, ?) WHERE room_id = ?",
        )
        .bind(now_iso)
        .bind(&room_id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

async fn purge_service_binding_primary_surface(
    pool: &SqlitePool,
    target_id_digest: &str,
    now_iso: &str,
) -> Result<(), DeletionJournalError> {
    let mut tx = begin_immediate(pool).await?;
    let rows = sqlx::query(
        "SELECT binding_id, status, revision, policy_version, revocation_epoch
         FROM service_bindings",
    )
    .fetch_all(&mut *tx)
    .await?;
    for row in rows {
        let binding_id: String = row.try_get("binding_id")?;
        if compute_resource_digest(&binding_id) != target_id_digest {
            continue;
        }
        let status: String = row.try_get("status")?;
        let revision = non_neg_u64(row.try_get::<i64, _>("revision")?, "invalid revision")?;
        if status != "revoked" {
            sqlx::query(
                "UPDATE service_bindings
                 SET status = 'revoked',
                     vault_status = 'revoked',
                     revoked_at = COALESCE(revoked_at, ?),
                     revision = ?,
                     updated_at = ?
                 WHERE binding_id = ?",
            )
            .bind(now_iso)
            .bind(checked_i64(
                revision.saturating_add(1),
                "revision overflow",
            )?)
            .bind(now_iso)
            .bind(&binding_id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("DELETE FROM service_binding_bot_grants WHERE binding_id = ?")
            .bind(&binding_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM service_binding_room_grants WHERE binding_id = ?")
            .bind(&binding_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn resolve_room_id_for_deletion(
    pool: &SqlitePool,
    owner_principal_id: &str,
    target_kind: DeletionTargetKind,
    target_id_digest: &str,
) -> Result<Option<RoomId>, DeletionJournalError> {
    let mut conn = pool.acquire().await?;
    match target_kind {
        DeletionTargetKind::TemporaryRoom => {
            let ids = find_room_ids_for_digest(&mut conn, target_id_digest).await?;
            Ok(ids.into_iter().find_map(|id| RoomId::parse(&id).ok()))
        }
        DeletionTargetKind::SavedMemory => {
            let rows = sqlx::query(
                "SELECT memory_id, room_id FROM memories WHERE owner_principal_id = ? AND room_id IS NOT NULL",
            )
            .bind(owner_principal_id)
            .fetch_all(&mut *conn)
            .await?;
            for row in rows {
                let mem_id: String = row.try_get("memory_id")?;
                if compute_resource_digest(&mem_id) == target_id_digest {
                    let room_id: String = row.try_get("room_id")?;
                    if let Ok(parsed) = RoomId::parse(&room_id) {
                        return Ok(Some(parsed));
                    }
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

async fn ensure_room_resource_row(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    created_at: &str,
) -> Result<(), DeletionJournalError> {
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES (?, NULL, ?, ?)",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .bind(created_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn advance_room_head_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(i64, i64), DeletionJournalError> {
    let row = sqlx::query(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let (next_rev, next_seq) = match row {
        Some(row) => {
            let rev: i64 = row.try_get("revision")?;
            let seq: i64 = row.try_get("last_event_sequence")?;
            let next_rev = rev.saturating_add(1);
            let next_seq = seq.saturating_add(1);
            sqlx::query(
                "UPDATE room_mutation_heads
                 SET revision = ?, last_event_sequence = ?
                 WHERE room_id = ?",
            )
            .bind(next_rev)
            .bind(next_seq)
            .bind(room_id.as_str())
            .execute(&mut *conn)
            .await?;
            (next_rev, next_seq)
        }
        None => {
            sqlx::query(
                "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence)
                 VALUES (?, 1, 1)",
            )
            .bind(room_id.as_str())
            .execute(&mut *conn)
            .await?;
            (1, 1)
        }
    };
    Ok((next_rev, next_seq))
}

fn derive_event_id(
    room_id: &RoomId,
    seq: i64,
    event_type: &str,
    entity_id: &str,
    occurred_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:deletion-event-id:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(seq.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(event_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(entity_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    format!("evt_{}", &encode_hex(&hasher.finalize())[..24])
}

fn parse_offset_cursor(raw: &str) -> Result<usize, DeletionJournalError> {
    let valid_chars = !raw.is_empty()
        && raw.len() <= MAX_IDENTIFIER_LEN
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'=' | b'-'));
    if !valid_chars {
        return Err(DeletionJournalError::Validation(DeletionValidationError {
            field: "cursor",
            code: "invalid_format",
            detail: "cursor format is invalid",
        }));
    }
    let Some(num) = raw.strip_prefix("off_") else {
        return Err(DeletionJournalError::Validation(DeletionValidationError {
            field: "cursor",
            code: "invalid_cursor",
            detail: "cursor value is invalid",
        }));
    };
    num.parse::<usize>().map_err(|_| {
        DeletionJournalError::Validation(DeletionValidationError {
            field: "cursor",
            code: "invalid_cursor",
            detail: "cursor offset is invalid",
        })
    })
}

fn deny_deletion_access(
    mode: PolicyMode,
    reason: PolicyDenialReason,
    caller: &ResolvedCaller,
    timestamp_epoch_ms: u64,
) -> DeletionJournalError {
    let audit = PolicyAuditRecord {
        outcome: PolicyOutcome::Deny,
        reason: Some(reason),
        mode,
        surface: ProtectedSurface::Memory,
        operation: OperationKind::Read,
        principal_id: Some(caller.initiating_user_id().clone()),
        acting_bot_id: caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
        room_id: caller.bot_attribution().map(|a| a.room_id().clone()),
        originating_execution: caller
            .bot_attribution()
            .map(|a| a.originating_execution().clone()),
        object_id: Option::<ResourceId>::None,
        destination_kind: None,
        policy_revision: Revision::new(1).expect("revision 1"),
        timestamp_epoch_ms,
    };
    DeletionJournalError::Unauthorized(Box::new(PolicyDenial {
        reason,
        audit: Box::new(audit),
    }))
}
