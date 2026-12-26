//! Memory lifecycle inspection, recall exclusion, non-destructive supersession
//! lineage and portable canonical JSON/Markdown export
//! (`terminalq-04-memory-services:T409`).
//!
//! Enforces R013 and D004/D006/D009:
//! - Reuses `terminalq_store::memory_store::MemoryStore` for four-scope memory
//!   mutations, recall exclusion, non-destructive versioned correction
//!   (`version + 1`, `supersedes_memory_id`), FTS5 retrieval and append-only
//!   recall auditing.
//! - Exposes owner inspection views combining a memory item, its non-forgotten
//!   origin/supersession lineage and its preserved append-only recall audit
//!   history (retained while excluded until forgotten).
//! - Generates canonical versioned JSON (`schema_version = "1.0"`) and an
//!   optional human-readable Markdown companion (`PrivacyExport`) containing
//!   strictly the authenticated human owner's authorized, non-forgotten,
//!   non-expired memories and supersession lineage, with zero credentials,
//!   zero `vault_ref` handles and zero other principals' records.

#![forbid(unsafe_code)]

use crate::memory_store::{
    CorrectMemoryRequest, MemoryCorrectionOutcome, MemoryItemRecord, MemoryMutationOutcome,
    MemoryRecallAuditRecord, MemoryStore, MemoryStoreError, MemoryValidationError,
    UpdateMemoryRequest, parse_memory_capture_method, parse_memory_confirmation_status,
    parse_memory_lifecycle_status, parse_memory_scope, parse_memory_visibility,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::memory::{
    MemoryConfidence, MemoryId, MemoryItem, MemoryItemSpec, MemoryLifecycleStatus, MemoryScope,
    MemoryVersion,
};
use terminalq_domain::policy::{
    CallerIdentity, OperationKind, PolicyAuditRecord, PolicyDenial, PolicyDenialReason, PolicyMode,
    PolicyOutcome, PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
    RoomPolicyContext,
};
use terminalq_domain::room::{ResourceId, Room, RoomId};

/// Canonical schema version stamped on every [`PrivacyExportRecord`] (D006).
pub const PRIVACY_EXPORT_SCHEMA_VERSION: &str = "1.0";

const MAX_IDENTIFIER_LEN: usize = 128;
const MAX_LINEAGE_DEPTH: usize = 1_024;
const DEFAULT_INSPECT_AUDIT_LIMIT: usize = 100;

fn non_neg_u64(value: i64, context: &'static str) -> Result<u64, MemoryStoreError> {
    u64::try_from(value).map_err(|_| MemoryStoreError::CorruptData(context))
}

// ============================================================================
// Wire-compatible export & lineage types matching contracts/openapi.yaml
// ============================================================================

/// Export format matching `components.schemas.PrivacyExportFormat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyExportFormat {
    Json,
    JsonWithMarkdown,
}

impl PrivacyExportFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::JsonWithMarkdown => "json_with_markdown",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, MemoryStoreError> {
        match raw {
            "json" => Ok(Self::Json),
            "json_with_markdown" => Ok(Self::JsonWithMarkdown),
            _ => Err(MemoryStoreError::Validation(MemoryValidationError {
                field: "format",
                code: "invalid_enum",
                detail: "format must be json or json_with_markdown",
            })),
        }
    }
}

/// Non-destructive supersession and provenance lineage edge matching
/// `components.schemas.MemoryLineageEdge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryLineageEdgeRecord {
    pub memory_id: String,
    pub version: u32,
    pub supersedes_memory_id: Option<String>,
    pub origin_evidence_ref: Option<String>,
    pub recorded_at: String,
}

/// Canonical versioned JSON memory export with optional Markdown companion
/// matching `components.schemas.PrivacyExport`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrivacyExportRecord {
    pub export_id: String,
    pub schema_version: String,
    pub owner_principal_id: String,
    pub format: PrivacyExportFormat,
    pub exported_at: String,
    pub memory_count: u64,
    pub items: Vec<MemoryItemRecord>,
    pub lineage: Vec<MemoryLineageEdgeRecord>,
    pub markdown_companion: Option<String>,
    pub excluded_forgotten_count: u64,
    pub vault_values_excluded: bool,
}

/// Ordered non-destructive supersession lineage chain for a single memory family
/// (`v1 -> v2 -> ... -> vN`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryLineageChain {
    pub root_memory_id: String,
    pub current_memory_id: String,
    pub versions: Vec<MemoryItemRecord>,
    pub edges: Vec<MemoryLineageEdgeRecord>,
}

/// Owner inspection view combining a memory item, its non-forgotten
/// supersession lineage and its append-only recall audit history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryInspectionView {
    pub memory: MemoryItemRecord,
    pub lineage: Vec<MemoryLineageEdgeRecord>,
    pub recall_audit: Vec<MemoryRecallAuditRecord>,
}

/// Owner request to generate a canonical versioned JSON (and optional Markdown)
/// memory export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportMemoriesRequest {
    pub format: PrivacyExportFormat,
    pub scopes: Option<Vec<MemoryScope>>,
    pub include_superseded: bool,
    pub include_excluded: bool,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

// ============================================================================
// MemoryLifecycleStore
// ============================================================================

/// High-level memory lifecycle, supersession-lineage inspection and portable
/// export store layered cleanly over [`MemoryStore`].
#[derive(Debug, Clone)]
pub struct MemoryLifecycleStore {
    memory_store: MemoryStore,
}

impl MemoryLifecycleStore {
    pub fn new(memory_store: MemoryStore) -> Self {
        Self { memory_store }
    }

    pub fn from_pool(pool: SqlitePool, mode: PolicyMode) -> Self {
        Self::new(MemoryStore::new(pool, mode))
    }

    pub fn memory_store(&self) -> &MemoryStore {
        &self.memory_store
    }

    pub fn pool(&self) -> &SqlitePool {
        self.memory_store.pool()
    }

    pub const fn policy(&self) -> PolicyService {
        self.memory_store.policy()
    }

    pub const fn mode(&self) -> PolicyMode {
        self.memory_store.mode()
    }

    /// Excludes or re-enables a memory for future recall via `MemoryStore::update_memory`,
    /// immediately omitting it from recall while preserving inspectable audit
    /// history until forgotten (R013).
    pub async fn exclude_from_recall(
        &self,
        caller: &ResolvedCaller,
        memory_id: &str,
        expected_revision: Revision,
        excluded: bool,
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<MemoryMutationOutcome, MemoryStoreError> {
        self.memory_store
            .update_memory(
                caller,
                memory_id,
                UpdateMemoryRequest {
                    expected_revision,
                    excluded_from_recall: Some(excluded),
                    expires_at: None,
                    scope: None,
                    room_id: None,
                    bot_id: None,
                    visibility: None,
                    confirmation_status: None,
                    now: now.to_owned(),
                    timestamp_epoch_ms,
                },
            )
            .await
    }

    /// Delegates general owner metadata/exclusion updates to [`MemoryStore::update_memory`].
    pub async fn update_memory(
        &self,
        caller: &ResolvedCaller,
        memory_id: &str,
        req: UpdateMemoryRequest,
    ) -> Result<MemoryMutationOutcome, MemoryStoreError> {
        self.memory_store
            .update_memory(caller, memory_id, req)
            .await
    }

    /// Delegates non-destructive versioned memory correction (`version + 1`,
    /// `supersedes_memory_id`) to [`MemoryStore::correct_memory`].
    pub async fn correct_memory(
        &self,
        caller: &ResolvedCaller,
        memory_id: &str,
        req: CorrectMemoryRequest,
    ) -> Result<MemoryCorrectionOutcome, MemoryStoreError> {
        self.memory_store
            .correct_memory(caller, memory_id, req)
            .await
    }

    /// Returns the owner's current monotonic `revocation_epoch` from
    /// `privacy_policy_epochs` ([`crate::INITIAL_REVOCATION_EPOCH`] when no
    /// policy epoch row exists yet, matching the schema `DEFAULT 1 CHECK
    /// (revocation_epoch >= 1)`).
    ///
    /// Used by HTTP export idempotency caches to ensure forgotten memories can
    /// never be replayed after a subsequent `forget_memory` or revocation.
    pub async fn current_owner_revocation_epoch(
        &self,
        owner_principal_id: &PrincipalId,
    ) -> Result<u64, MemoryStoreError> {
        let mut conn = self.pool().acquire().await?;
        let row = sqlx::query(
            "SELECT revocation_epoch
             FROM privacy_policy_epochs
             WHERE owner_principal_id = ?",
        )
        .bind(owner_principal_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        match row {
            Some(row) => {
                let raw: i64 = row.try_get("revocation_epoch")?;
                let epoch = non_neg_u64(raw, "invalid revocation_epoch")?;
                if epoch < crate::INITIAL_REVOCATION_EPOCH {
                    return Err(MemoryStoreError::CorruptData("invalid revocation_epoch"));
                }
                Ok(epoch)
            }
            None => Ok(crate::INITIAL_REVOCATION_EPOCH),
        }
    }

    /// Inspects one authorized memory item along with its non-forgotten
    /// supersession lineage and preserved append-only recall audit history.
    ///
    /// Excluded memories remain inspectable with full recall audit history for
    /// their human owner until forgotten. Forgotten items fail closed with
    /// [`MemoryStoreError::NotFound`]; unauthorized callers fail closed with
    /// [`MemoryStoreError::Unauthorized`].
    pub async fn inspect_memory(
        &self,
        caller: &ResolvedCaller,
        memory_id: &str,
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<MemoryInspectionView, MemoryStoreError> {
        let memory = self
            .memory_store
            .get_memory(caller, memory_id, now, timestamp_epoch_ms)
            .await?;
        let chain = self
            .inspect_lineage(caller, memory_id, now, timestamp_epoch_ms)
            .await?;

        let is_owner_human = caller.bot_attribution().is_none()
            && caller.initiating_user_id().as_str() == memory.owner_principal_id;
        let recall_audit = if is_owner_human {
            self.memory_store
                .list_recall_audits(caller, Some(memory_id), Some(DEFAULT_INSPECT_AUDIT_LIMIT))
                .await?
        } else {
            Vec::new()
        };

        Ok(MemoryInspectionView {
            memory,
            lineage: chain.edges,
            recall_audit,
        })
    }

    /// Resolves the ordered, non-forgotten origin and supersession lineage chain
    /// containing `memory_id` (`v1 -> v2 -> ... -> vN`).
    ///
    /// Forgotten versions are strictly excluded and links pointing to forgotten
    /// versions are scrubbed so forgotten IDs never resurface.
    pub async fn inspect_lineage(
        &self,
        caller: &ResolvedCaller,
        memory_id: &str,
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<MemoryLineageChain, MemoryStoreError> {
        validate_prefixed_identifier(memory_id, "memory_id")?;
        let now_dt = validate_utc_timestamp(now, "now")?;
        let now_ms = datetime_to_epoch_ms(now_dt);

        // Enforce access control on the requested node first (fail closed 403/404).
        let anchor = self
            .memory_store
            .get_memory(caller, memory_id, now, timestamp_epoch_ms)
            .await?;

        let mut tx = self.pool().begin().await?;
        let owner_policy_version =
            read_owner_policy_version(&mut tx, &anchor.owner_principal_id).await?;
        let owner_policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        let is_owner_human = caller.bot_attribution().is_none()
            && caller.initiating_user_id().as_str() == anchor.owner_principal_id;

        let mut room_cache: BTreeMap<String, Option<LoadedRoomContext>> = BTreeMap::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut forgotten_ids: HashSet<String> = HashSet::new();
        let mut collected: Vec<MemoryItemRecord> = Vec::new();

        // Walk backward to oldest non-forgotten ancestor and forward to newest non-forgotten successor.
        let mut queue: Vec<String> = vec![anchor.memory_id.clone()];
        while let Some(current_id) = queue.pop() {
            if !visited.insert(current_id.clone()) {
                continue;
            }
            if visited.len() > MAX_LINEAGE_DEPTH {
                return Err(MemoryStoreError::CorruptData(
                    "memory lineage depth exceeded safety limit",
                ));
            }
            let Some(row) = load_memory_row_by_id(&mut tx, &current_id).await? else {
                continue;
            };
            if is_forgotten_row(&row) {
                forgotten_ids.insert(row.memory_id);
                continue;
            }

            let item = hydrate_memory_item(&row)?;
            if !is_owner_human {
                let authorized = authorize_non_owner_lineage_read(
                    &self.policy(),
                    &mut tx,
                    &mut room_cache,
                    caller,
                    &item,
                    owner_policy_rev,
                    now_dt,
                    now_ms,
                )
                .await?;
                if !authorized {
                    continue;
                }
            }

            if let Some(ref prev) = row.supersedes_memory_id {
                if !visited.contains(prev) {
                    queue.push(prev.clone());
                }
            }
            if let Some(ref next) = row.superseded_by_memory_id {
                if !visited.contains(next) {
                    queue.push(next.clone());
                }
            }

            collected.push(row.into_record());
        }

        tx.commit().await?;

        // Scrub any links pointing to forgotten or unauthorized versions outside `collected`.
        let visible_ids: HashSet<String> = collected.iter().map(|m| m.memory_id.clone()).collect();
        for item in &mut collected {
            if let Some(ref prev) = item.supersedes_memory_id {
                if forgotten_ids.contains(prev) || !visible_ids.contains(prev) {
                    item.supersedes_memory_id = None;
                }
            }
            if let Some(ref next) = item.superseded_by_memory_id {
                if forgotten_ids.contains(next) || !visible_ids.contains(next) {
                    item.superseded_by_memory_id = None;
                }
            }
        }

        collected.sort_by(|a, b| {
            a.version
                .cmp(&b.version)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.memory_id.cmp(&b.memory_id))
        });

        let root_memory_id = collected
            .first()
            .map(|m| m.memory_id.clone())
            .unwrap_or_else(|| anchor.memory_id.clone());
        let current_memory_id = collected
            .last()
            .map(|m| m.memory_id.clone())
            .unwrap_or_else(|| anchor.memory_id.clone());
        let edges = collected.iter().map(lineage_edge_from_record).collect();

        Ok(MemoryLineageChain {
            root_memory_id,
            current_memory_id,
            versions: collected,
            edges,
        })
    }

    /// Generates a canonical versioned JSON (`schema_version = "1.0"`) export
    /// with an optional human-readable Markdown companion containing strictly
    /// the authenticated human owner's authorized, non-forgotten, non-expired
    /// memories and supersession lineage (R013, D006).
    ///
    /// Strictly enforces:
    /// - Human owner only (bots fail closed with [`MemoryStoreError::Unauthorized`]).
    /// - Zero other principals' records (even in shared rooms).
    /// - Zero forgotten or forgetting items (counted in `excluded_forgotten_count`
    ///   and scrubbed from any supersession link references).
    /// - Zero credentials or vault handles (`vault_values_excluded = true`).
    /// - Room-scoped memories require active membership and non-expired room state
    ///   verified via [`PolicyService::authorize_object_access`].
    pub async fn export_memories(
        &self,
        caller: &ResolvedCaller,
        req: ExportMemoriesRequest,
    ) -> Result<PrivacyExportRecord, MemoryStoreError> {
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        let now_iso = format_utc(now_dt);
        let now_ms = datetime_to_epoch_ms(now_dt);

        // Validate optional scopes filter (`minItems: 1`, `uniqueItems: true`).
        let allowed_scopes: Option<HashSet<MemoryScope>> = match req.scopes {
            Some(scopes) => {
                if scopes.is_empty() {
                    return Err(MemoryStoreError::Validation(MemoryValidationError {
                        field: "scopes",
                        code: "min_items",
                        detail: "scopes must contain at least one memory scope",
                    }));
                }
                let mut set = HashSet::with_capacity(scopes.len());
                for scope in scopes {
                    if !set.insert(scope) {
                        return Err(MemoryStoreError::Validation(MemoryValidationError {
                            field: "scopes",
                            code: "duplicate_items",
                            detail: "scopes must not contain duplicate memory scopes",
                        }));
                    }
                }
                Some(set)
            }
            None => None,
        };

        // Snapshot read transaction ensures consistent counts, items and lineage.
        let mut tx = self.pool().begin().await?;
        let owner_id = caller.initiating_user_id();
        let owner_policy_version = read_owner_policy_version(&mut tx, owner_id.as_str()).await?;
        let owner_policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        // Fail closed for bot callers (human owner export only).
        if caller.bot_attribution().is_some()
            || !matches!(caller.identity(), CallerIdentity::Human { .. })
        {
            return Err(deny_export(
                self.mode(),
                PolicyDenialReason::BotMutationDenied,
                caller,
                owner_policy_rev,
                req.timestamp_epoch_ms,
            ));
        }

        // Load strictly this owner's memory rows; zero other principals' rows are queried.
        let owner_rows = load_all_owner_memory_rows(&mut tx, owner_id.as_str()).await?;

        let mut room_cache: BTreeMap<String, Option<LoadedRoomContext>> = BTreeMap::new();
        let mut forgotten_ids: HashSet<String> = HashSet::new();
        let mut excluded_forgotten_count: u64 = 0;

        // First pass: index forgotten IDs (for scrubbing) and authorized non-forgotten rows.
        let mut authorized_by_id: HashMap<String, (MemoryItemRecord, MemoryScope)> = HashMap::new();
        let mut selected_ids: Vec<String> = Vec::new();

        for row in owner_rows {
            if row.owner_principal_id != owner_id.as_str() {
                continue;
            }
            let row_scope = parse_memory_scope(&row.scope)
                .map_err(|_| MemoryStoreError::CorruptData("corrupt memory scope"))?;
            let matches_scope_filter = allowed_scopes
                .as_ref()
                .is_none_or(|scopes| scopes.contains(&row_scope));

            if is_forgotten_row(&row) {
                forgotten_ids.insert(row.memory_id);
                if matches_scope_filter {
                    excluded_forgotten_count = excluded_forgotten_count
                        .checked_add(1)
                        .ok_or(MemoryStoreError::CorruptData("forgotten count overflow"))?;
                }
                continue;
            }

            if !matches_scope_filter {
                continue;
            }

            let item = hydrate_memory_item(&row)?;
            if item.is_expired_at(now_ms) {
                continue;
            }

            // Enforce centralized PolicyService object authorization (`OperationKind::Export`),
            // including active room membership and non-expired room checks for room scopes.
            let authorized = authorize_owner_export_item(
                &self.policy(),
                &mut tx,
                &mut room_cache,
                caller,
                &item,
                owner_policy_rev,
                now_dt,
                req.timestamp_epoch_ms,
            )
            .await?;
            if !authorized {
                continue;
            }

            let include_in_items = match item.status() {
                MemoryLifecycleStatus::Active => {
                    if item.excluded_from_recall() {
                        req.include_excluded
                    } else {
                        true
                    }
                }
                MemoryLifecycleStatus::Excluded => req.include_excluded,
                MemoryLifecycleStatus::Superseded => req.include_superseded,
                MemoryLifecycleStatus::Forgetting | MemoryLifecycleStatus::Forgotten => false,
            };

            let memory_id = row.memory_id.clone();
            authorized_by_id.insert(memory_id.clone(), (row.into_record(), row_scope));
            if include_in_items {
                selected_ids.push(memory_id);
            }
        }

        tx.commit().await?;

        // Build exported `items` (scrubbing references to forgotten/unauthorized IDs).
        let mut items: Vec<MemoryItemRecord> = Vec::with_capacity(selected_ids.len());
        for id in &selected_ids {
            if let Some((record, _)) = authorized_by_id.get(id) {
                let mut sanitized = record.clone();
                scrub_invisible_links(&mut sanitized, &forgotten_ids, &authorized_by_id);
                items.push(sanitized);
            }
        }

        // Canonical deterministic ordering of exported items:
        // (scope_rank, created_at, version, memory_id).
        items.sort_by(|a, b| {
            scope_sort_rank(&a.scope)
                .cmp(&scope_sort_rank(&b.scope))
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.version.cmp(&b.version))
                .then_with(|| a.memory_id.cmp(&b.memory_id))
        });

        // Build non-forgotten, authorized supersession lineage edges for all exported
        // items plus their authorized, non-forgotten superseded ancestors within scope.
        let mut lineage_seen: HashSet<String> = HashSet::new();
        let mut lineage: Vec<MemoryLineageEdgeRecord> = Vec::new();
        for item in &items {
            let mut cursor_id = Some(item.memory_id.clone());
            let mut depth = 0usize;
            while let Some(curr_id) = cursor_id {
                if !lineage_seen.insert(curr_id.clone()) {
                    break;
                }
                depth += 1;
                if depth > MAX_LINEAGE_DEPTH {
                    return Err(MemoryStoreError::CorruptData(
                        "memory lineage depth exceeded safety limit",
                    ));
                }
                let Some((rec, _)) = authorized_by_id.get(&curr_id) else {
                    break;
                };
                let mut edge_rec = rec.clone();
                scrub_invisible_links(&mut edge_rec, &forgotten_ids, &authorized_by_id);
                let next_parent = edge_rec.supersedes_memory_id.clone();
                lineage.push(lineage_edge_from_record(&edge_rec));
                cursor_id = next_parent;
            }
        }

        // Canonical deterministic ordering of lineage edges.
        lineage.sort_by(|a, b| {
            a.recorded_at
                .cmp(&b.recorded_at)
                .then_with(|| a.version.cmp(&b.version))
                .then_with(|| a.memory_id.cmp(&b.memory_id))
        });

        let memory_count = items.len() as u64;
        let export_id = derive_export_id(
            owner_id.as_str(),
            req.format,
            allowed_scopes.as_ref(),
            &now_iso,
            req.include_superseded,
            req.include_excluded,
            &items,
            &lineage,
            excluded_forgotten_count,
        );

        let mut record = PrivacyExportRecord {
            export_id,
            schema_version: PRIVACY_EXPORT_SCHEMA_VERSION.to_owned(),
            owner_principal_id: owner_id.as_str().to_owned(),
            format: req.format,
            exported_at: now_iso,
            memory_count,
            items,
            lineage,
            markdown_companion: None,
            excluded_forgotten_count,
            vault_values_excluded: true,
        };

        if req.format == PrivacyExportFormat::JsonWithMarkdown {
            record.markdown_companion = Some(render_markdown_companion(&record));
        }

        Ok(record)
    }
}

// ============================================================================
// Canonical JSON & human-readable Markdown rendering
// ============================================================================

/// Serializes a [`PrivacyExportRecord`] as deterministic canonical JSON.
pub fn render_canonical_export_json(
    export: &PrivacyExportRecord,
) -> Result<String, MemoryStoreError> {
    serde_json::to_string_pretty(export)
        .map_err(|_| MemoryStoreError::CorruptData("failed to serialize canonical export JSON"))
}

/// Renders a human-readable Markdown companion for a [`PrivacyExportRecord`].
///
/// Always produces non-empty Markdown (`minLength: 1`) containing only the
/// exported authorized, non-forgotten memories and supersession lineage with
/// zero vault values or external credentials.
pub fn render_markdown_companion(export: &PrivacyExportRecord) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# TerminalQ Memory Export");
    let _ = writeln!(out);
    let _ = writeln!(out, "- **Export ID:** `{}`", export.export_id);
    let _ = writeln!(out, "- **Schema Version:** `{}`", export.schema_version);
    let _ = writeln!(out, "- **Owner:** `{}`", export.owner_principal_id);
    let _ = writeln!(out, "- **Exported At:** `{}`", export.exported_at);
    let _ = writeln!(out, "- **Memory Count:** {}", export.memory_count);
    let _ = writeln!(
        out,
        "- **Excluded Forgotten Memories:** {}",
        export.excluded_forgotten_count
    );
    let _ = writeln!(
        out,
        "- **Vault Values Excluded:** {}",
        export.vault_values_excluded
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "> Vault credentials, forgotten memories and other principals' records are strictly excluded from this export."
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "## Memories");
    let _ = writeln!(out);

    if export.items.is_empty() {
        let _ = writeln!(
            out,
            "_No authorized, non-forgotten memories matched the selected export filters._"
        );
    } else {
        for item in &export.items {
            let safe_heading = sanitize_markdown_heading(&item.subject);
            let _ = writeln!(out, "### {safe_heading}");
            let _ = writeln!(out);
            let _ = writeln!(out, "- **Memory ID:** `{}`", item.memory_id);
            let _ = writeln!(out, "- **Scope:** `{}`", item.scope);
            let _ = writeln!(out, "- **Version:** {}", item.version);
            let _ = writeln!(out, "- **Status:** `{}`", item.status);
            let _ = writeln!(
                out,
                "- **Confirmation:** `{}` (`{}`)",
                item.confirmation_status, item.capture_method
            );
            let _ = writeln!(
                out,
                "- **Excluded From Recall:** {}",
                item.excluded_from_recall
            );
            if let Some(ref room_id) = item.room_id {
                let _ = writeln!(out, "- **Room ID:** `{room_id}`");
            }
            if let Some(ref bot_id) = item.bot_id {
                let _ = writeln!(out, "- **Bot ID:** `{bot_id}`");
            }
            if let Some(ref origin) = item.origin_evidence_ref {
                let _ = writeln!(out, "- **Origin Evidence:** `{origin}`");
            }
            if let Some(ref prev) = item.supersedes_memory_id {
                let _ = writeln!(out, "- **Supersedes:** `{prev}`");
            }
            if let Some(ref next) = item.superseded_by_memory_id {
                let _ = writeln!(out, "- **Superseded By:** `{next}`");
            }
            if let Some(ref expires_at) = item.expires_at {
                let _ = writeln!(out, "- **Expires At:** `{expires_at}`");
            }
            let _ = writeln!(out, "- **Created At:** `{}`", item.created_at);
            let _ = writeln!(out, "- **Updated At:** `{}`", item.updated_at);
            let _ = writeln!(out);
            for line in item.content.lines() {
                let _ = writeln!(out, "> {line}");
            }
            let _ = writeln!(out);
        }
    }

    let _ = writeln!(out, "## Supersession Lineage");
    let _ = writeln!(out);
    if export.lineage.is_empty() {
        let _ = writeln!(
            out,
            "_No supersession or provenance lineage edges recorded._"
        );
    } else {
        for edge in &export.lineage {
            let prev = edge.supersedes_memory_id.as_deref().unwrap_or("none");
            let origin = edge.origin_evidence_ref.as_deref().unwrap_or("none");
            let _ = writeln!(
                out,
                "- `{}` (v{}, recorded `{}`): supersedes `{}`, origin `{}`",
                edge.memory_id, edge.version, edge.recorded_at, prev, origin
            );
        }
    }

    out
}

fn sanitize_markdown_heading(raw: &str) -> String {
    let collapsed: String = raw
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            '#' => ' ',
            _ => c,
        })
        .collect();
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        "Untitled Memory".to_owned()
    } else {
        trimmed.to_owned()
    }
}

// ============================================================================
// Internal SQLite, authorization & canonical helpers
// ============================================================================

#[derive(Debug, Clone)]
struct MemoryRow {
    memory_id: String,
    owner_principal_id: String,
    subject: String,
    content: String,
    scope: String,
    visibility: String,
    author_principal_id: String,
    origin_evidence_ref: Option<String>,
    capture_method: String,
    confidence: f64,
    confirmation_status: String,
    status: String,
    excluded_from_recall: bool,
    version: u32,
    revision: u64,
    policy_version: u64,
    supersedes_memory_id: Option<String>,
    superseded_by_memory_id: Option<String>,
    room_id: Option<String>,
    bot_id: Option<String>,
    recall_count: u64,
    expires_at: Option<String>,
    created_at: String,
    updated_at: String,
}

impl MemoryRow {
    fn into_record(self) -> MemoryItemRecord {
        MemoryItemRecord {
            memory_id: self.memory_id,
            owner_principal_id: self.owner_principal_id,
            subject: self.subject,
            content: self.content,
            scope: self.scope,
            visibility: self.visibility,
            author_principal_id: self.author_principal_id,
            origin_evidence_ref: self.origin_evidence_ref,
            capture_method: self.capture_method,
            confidence: self.confidence,
            confirmation_status: self.confirmation_status,
            status: self.status,
            excluded_from_recall: self.excluded_from_recall,
            version: self.version,
            revision: self.revision,
            policy_version: self.policy_version,
            supersedes_memory_id: self.supersedes_memory_id,
            superseded_by_memory_id: self.superseded_by_memory_id,
            room_id: self.room_id,
            bot_id: self.bot_id,
            recall_count: self.recall_count,
            expires_at: self.expires_at,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

struct LoadedRoomContext {
    room_context: RoomPolicyContext,
    policy_version: Revision,
}

fn is_forgotten_row(row: &MemoryRow) -> bool {
    matches!(row.status.as_str(), "forgetting" | "forgotten") || row.visibility == "deleted"
}

fn lineage_edge_from_record(rec: &MemoryItemRecord) -> MemoryLineageEdgeRecord {
    MemoryLineageEdgeRecord {
        memory_id: rec.memory_id.clone(),
        version: rec.version,
        supersedes_memory_id: rec.supersedes_memory_id.clone(),
        origin_evidence_ref: rec.origin_evidence_ref.clone(),
        recorded_at: rec.created_at.clone(),
    }
}

fn scrub_invisible_links(
    record: &mut MemoryItemRecord,
    forgotten_ids: &HashSet<String>,
    authorized_by_id: &HashMap<String, (MemoryItemRecord, MemoryScope)>,
) {
    if let Some(ref prev) = record.supersedes_memory_id {
        if forgotten_ids.contains(prev) || !authorized_by_id.contains_key(prev) {
            record.supersedes_memory_id = None;
        }
    }
    if let Some(ref next) = record.superseded_by_memory_id {
        if forgotten_ids.contains(next) || !authorized_by_id.contains_key(next) {
            record.superseded_by_memory_id = None;
        }
    }
}

fn scope_sort_rank(scope: &str) -> u8 {
    match scope {
        "user_private" => 0,
        "user_bot" => 1,
        "room_shared" => 2,
        "room_bot" => 3,
        _ => 4,
    }
}

#[allow(clippy::too_many_arguments)]
fn derive_export_id(
    owner_principal_id: &str,
    format: PrivacyExportFormat,
    allowed_scopes: Option<&HashSet<MemoryScope>>,
    exported_at: &str,
    include_superseded: bool,
    include_excluded: bool,
    items: &[MemoryItemRecord],
    lineage: &[MemoryLineageEdgeRecord],
    excluded_forgotten_count: u64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:privacy_export:v1\0");
    hasher.update(owner_principal_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(format.as_str().as_bytes());
    hasher.update(b"\0");
    match allowed_scopes {
        None => hasher.update([0u8]),
        Some(scopes) => {
            hasher.update([1u8]);
            let mut sorted: Vec<&str> = scopes.iter().map(|s| s.as_str()).collect();
            sorted.sort_unstable();
            for s in sorted {
                hasher.update(s.as_bytes());
                hasher.update(b",");
            }
        }
    }
    hasher.update(b"\0");
    hasher.update(exported_at.as_bytes());
    hasher.update([u8::from(include_superseded), u8::from(include_excluded)]);
    hasher.update(excluded_forgotten_count.to_be_bytes());
    for item in items {
        hasher.update(item.memory_id.as_bytes());
        hasher.update(item.revision.to_be_bytes());
        hasher.update(b"\0");
    }
    for edge in lineage {
        hasher.update(edge.memory_id.as_bytes());
        hasher.update(edge.version.to_be_bytes());
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    let mut out = String::from("exp_");
    for byte in &digest[..12] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

async fn read_owner_policy_version(
    conn: &mut SqliteConnection,
    owner_principal_id: &str,
) -> Result<u64, MemoryStoreError> {
    let row = sqlx::query(
        "SELECT policy_version
         FROM privacy_policy_epochs
         WHERE owner_principal_id = ?",
    )
    .bind(owner_principal_id)
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        Some(row) => {
            let raw: i64 = row.try_get("policy_version")?;
            non_neg_u64(raw, "invalid policy_version")
        }
        None => Ok(1),
    }
}

async fn load_memory_row_by_id(
    conn: &mut SqliteConnection,
    memory_id: &str,
) -> Result<Option<MemoryRow>, MemoryStoreError> {
    let row = sqlx::query(
        "SELECT memory_id, owner_principal_id, subject, content, scope, visibility,
                author_principal_id, origin_evidence_ref, capture_method, confidence,
                confirmation_status, status, excluded_from_recall, version, revision,
                policy_version, supersedes_memory_id, superseded_by_memory_id,
                room_id, bot_id, recall_count, expires_at, created_at, updated_at
         FROM memories
         WHERE memory_id = ?",
    )
    .bind(memory_id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(decode_memory_row).transpose()
}

async fn load_all_owner_memory_rows(
    conn: &mut SqliteConnection,
    owner_principal_id: &str,
) -> Result<Vec<MemoryRow>, MemoryStoreError> {
    let rows = sqlx::query(
        "SELECT memory_id, owner_principal_id, subject, content, scope, visibility,
                author_principal_id, origin_evidence_ref, capture_method, confidence,
                confirmation_status, status, excluded_from_recall, version, revision,
                policy_version, supersedes_memory_id, superseded_by_memory_id,
                room_id, bot_id, recall_count, expires_at, created_at, updated_at
         FROM memories
         WHERE owner_principal_id = ?
         ORDER BY created_at ASC, version ASC, memory_id ASC",
    )
    .bind(owner_principal_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(decode_memory_row(row)?);
    }
    Ok(out)
}

fn decode_memory_row(row: &sqlx::sqlite::SqliteRow) -> Result<MemoryRow, MemoryStoreError> {
    let version_i64: i64 = row.try_get("version")?;
    let revision_i64: i64 = row.try_get("revision")?;
    let policy_i64: i64 = row.try_get("policy_version")?;
    let recall_i64: i64 = row.try_get("recall_count")?;
    let excluded_i64: i64 = row.try_get("excluded_from_recall")?;
    Ok(MemoryRow {
        memory_id: row.try_get("memory_id")?,
        owner_principal_id: row.try_get("owner_principal_id")?,
        subject: row.try_get("subject")?,
        content: row.try_get("content")?,
        scope: row.try_get("scope")?,
        visibility: row.try_get("visibility")?,
        author_principal_id: row.try_get("author_principal_id")?,
        origin_evidence_ref: row.try_get("origin_evidence_ref")?,
        capture_method: row.try_get("capture_method")?,
        confidence: row.try_get("confidence")?,
        confirmation_status: row.try_get("confirmation_status")?,
        status: row.try_get("status")?,
        excluded_from_recall: excluded_i64 != 0,
        version: u32::try_from(version_i64)
            .map_err(|_| MemoryStoreError::CorruptData("invalid memory version"))?,
        revision: non_neg_u64(revision_i64, "invalid memory revision")?,
        policy_version: non_neg_u64(policy_i64, "invalid memory policy_version")?,
        supersedes_memory_id: row.try_get("supersedes_memory_id")?,
        superseded_by_memory_id: row.try_get("superseded_by_memory_id")?,
        room_id: row.try_get("room_id")?,
        bot_id: row.try_get("bot_id")?,
        recall_count: non_neg_u64(recall_i64, "invalid memory recall_count")?,
        expires_at: row.try_get("expires_at")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn hydrate_memory_item(row: &MemoryRow) -> Result<MemoryItem, MemoryStoreError> {
    let created_dt = validate_utc_timestamp(&row.created_at, "created_at")
        .map_err(|_| MemoryStoreError::CorruptData("corrupt created_at timestamp"))?;
    let updated_dt = validate_utc_timestamp(&row.updated_at, "updated_at")
        .map_err(|_| MemoryStoreError::CorruptData("corrupt updated_at timestamp"))?;
    let expires_ms = match row.expires_at.as_deref() {
        Some(raw) => Some(datetime_to_epoch_ms(
            validate_utc_timestamp(raw, "expires_at")
                .map_err(|_| MemoryStoreError::CorruptData("corrupt expires_at timestamp"))?,
        )),
        None => None,
    };

    MemoryItem::from_spec(MemoryItemSpec {
        memory_id: MemoryId::parse(&row.memory_id)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory_id"))?,
        owner_principal_id: PrincipalId::parse(&row.owner_principal_id)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt owner_principal_id"))?,
        subject: row.subject.clone(),
        content: row.content.clone(),
        scope: parse_memory_scope(&row.scope)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory scope"))?,
        room_id: row
            .room_id
            .as_deref()
            .map(RoomId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory room_id"))?,
        bot_id: row
            .bot_id
            .as_deref()
            .map(BotId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory bot_id"))?,
        visibility: parse_memory_visibility(&row.visibility)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory visibility"))?,
        author_principal_id: PrincipalId::parse(&row.author_principal_id)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt author_principal_id"))?,
        origin_evidence_ref: row
            .origin_evidence_ref
            .as_deref()
            .map(ResourceId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt origin_evidence_ref"))?,
        capture_method: parse_memory_capture_method(&row.capture_method)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt capture_method"))?,
        created_at: datetime_to_epoch_ms(created_dt),
        updated_at: datetime_to_epoch_ms(updated_dt),
        expires_at: expires_ms,
        confidence: MemoryConfidence::new(row.confidence)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt confidence"))?,
        confirmation_status: parse_memory_confirmation_status(&row.confirmation_status)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt confirmation_status"))?,
        status: parse_memory_lifecycle_status(&row.status)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory status"))?,
        excluded_from_recall: row.excluded_from_recall,
        version: MemoryVersion::new(row.version)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory version"))?,
        revision: Revision::new(row.revision)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory revision"))?,
        policy_version: Revision::new(row.policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory policy_version"))?,
        supersedes_memory_id: row
            .supersedes_memory_id
            .as_deref()
            .map(MemoryId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt supersedes_memory_id"))?,
        superseded_by_memory_id: row
            .superseded_by_memory_id
            .as_deref()
            .map(MemoryId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt superseded_by_memory_id"))?,
    })
    .map_err(|_| MemoryStoreError::CorruptData("stored memory row violated domain invariants"))
}

#[allow(clippy::too_many_arguments)]
async fn authorize_owner_export_item(
    policy: &PolicyService,
    conn: &mut SqliteConnection,
    room_cache: &mut BTreeMap<String, Option<LoadedRoomContext>>,
    caller: &ResolvedCaller,
    item: &MemoryItem,
    owner_policy_rev: Revision,
    now_dt: DateTime<Utc>,
    timestamp_epoch_ms: u64,
) -> Result<bool, MemoryStoreError> {
    if item.owner_principal_id() != caller.initiating_user_id() {
        return Ok(false);
    }
    let room_ctx = get_cached_room_context(conn, room_cache, item.room_id(), now_dt).await?;
    if item.room_id().is_some() {
        let Some(ctx) = room_ctx else {
            return Ok(false);
        };
        if !ctx
            .room_context
            .room()
            .has_member(caller.initiating_user_id())
        {
            return Ok(false);
        }
    }
    let protected = item.to_protected_object();
    let effective_policy_rev = room_ctx
        .map(|ctx| ctx.policy_version)
        .unwrap_or(owner_policy_rev);
    Ok(policy
        .authorize_object_access(
            caller,
            &protected,
            room_ctx.map(|ctx| &ctx.room_context),
            OperationKind::Export,
            effective_policy_rev,
            timestamp_epoch_ms,
        )
        .is_ok())
}

#[allow(clippy::too_many_arguments)]
async fn authorize_non_owner_lineage_read(
    policy: &PolicyService,
    conn: &mut SqliteConnection,
    room_cache: &mut BTreeMap<String, Option<LoadedRoomContext>>,
    caller: &ResolvedCaller,
    item: &MemoryItem,
    owner_policy_rev: Revision,
    now_dt: DateTime<Utc>,
    now_ms: u64,
) -> Result<bool, MemoryStoreError> {
    if item.is_expired_at(now_ms)
        || item.excluded_from_recall()
        || item.status() == MemoryLifecycleStatus::Excluded
    {
        return Ok(false);
    }
    let room_ctx = get_cached_room_context(conn, room_cache, item.room_id(), now_dt).await?;
    if item.room_id().is_some() {
        let Some(ctx) = room_ctx else {
            return Ok(false);
        };
        if !ctx
            .room_context
            .room()
            .has_member(caller.initiating_user_id())
        {
            return Ok(false);
        }
    }
    let protected = item.to_protected_object();
    let effective_policy_rev = room_ctx
        .map(|ctx| ctx.policy_version)
        .unwrap_or(owner_policy_rev);
    Ok(policy
        .authorize_object_access(
            caller,
            &protected,
            room_ctx.map(|ctx| &ctx.room_context),
            OperationKind::Read,
            effective_policy_rev,
            now_ms,
        )
        .is_ok())
}

async fn get_cached_room_context<'a>(
    conn: &mut SqliteConnection,
    cache: &'a mut BTreeMap<String, Option<LoadedRoomContext>>,
    room_id: Option<&RoomId>,
    now_dt: DateTime<Utc>,
) -> Result<Option<&'a LoadedRoomContext>, MemoryStoreError> {
    let Some(room_id) = room_id else {
        return Ok(None);
    };
    let key = room_id.as_str().to_owned();
    if !cache.contains_key(&key) {
        let loaded = load_active_room_context(conn, room_id, now_dt).await?;
        cache.insert(key.clone(), loaded);
    }
    Ok(cache.get(&key).and_then(Option::as_ref))
}

async fn load_active_room_context(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    now_dt: DateTime<Utc>,
) -> Result<Option<LoadedRoomContext>, MemoryStoreError> {
    let room_row = sqlx::query(
        "SELECT r.id, r.owner_principal_id, r.title,
                p.display_name AS owner_display_name,
                COALESCE(rs.room_kind, 'persistent') AS room_kind,
                COALESCE(rs.room_status, 'active') AS room_status,
                rs.expires_at,
                COALESCE(rpp.policy_version, 1) AS policy_version
         FROM rooms AS r
         JOIN principals AS p ON p.id = r.owner_principal_id
         LEFT JOIN room_settings AS rs ON rs.room_id = r.id
         LEFT JOIN room_privacy_policies AS rpp ON rpp.room_id = r.id
         WHERE r.id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    let Some(room_row) = room_row else {
        return Ok(None);
    };

    let room_kind_str: String = room_row.try_get("room_kind")?;
    let room_status_str: String = room_row.try_get("room_status")?;
    let expires_at: Option<String> = room_row.try_get("expires_at")?;

    let expired = if room_status_str == "expired" {
        true
    } else if room_kind_str == "temporary" {
        match expires_at.as_deref() {
            Some(exp) => validate_utc_timestamp(exp, "expires_at")
                .map(|dt| dt <= now_dt)
                .unwrap_or(true),
            None => false,
        }
    } else {
        false
    };
    if expired {
        return Ok(None);
    }

    let owner_id_str: String = room_row.try_get("owner_principal_id")?;
    let owner_display_name: String = room_row.try_get("owner_display_name")?;
    let policy_version_i64: i64 = room_row.try_get("policy_version")?;
    let policy_version = Revision::new(non_neg_u64(policy_version_i64, "invalid policy_version")?)
        .map_err(|_| MemoryStoreError::CorruptData("invalid room policy_version"))?;

    let owner_id = PrincipalId::parse(&owner_id_str)
        .map_err(|_| MemoryStoreError::CorruptData("corrupt room owner_principal_id"))?;
    let owner_principal =
        Principal::new(owner_id.clone(), PrincipalKind::Human, owner_display_name)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt room owner principal"))?;

    let member_rows = sqlx::query(
        "SELECT rm.principal_id, rm.role, p.kind
         FROM room_members AS rm
         JOIN principals AS p ON p.id = rm.principal_id
         LEFT JOIN room_member_details AS rmd
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
         WHERE rm.room_id = ?
           AND (rmd.status IS NULL OR rmd.status = 'active')",
    )
    .bind(room_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    let mut member_ids = vec![owner_id.clone()];
    let mut member_roles: Vec<(PrincipalId, PrincipalRole)> =
        vec![(owner_id.clone(), PrincipalRole::Owner)];
    let mut allowed_bots: Vec<BotId> = Vec::new();
    for mrow in member_rows {
        let pid_str: String = mrow.try_get("principal_id")?;
        let role_str: String = mrow.try_get("role")?;
        let kind_str: String = mrow.try_get("kind")?;
        let pid = PrincipalId::parse(&pid_str)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt room member principal_id"))?;
        if kind_str == "bot" {
            if let Ok(bot_id) = BotId::parse(&pid_str) {
                allowed_bots.push(bot_id);
            }
        }
        member_ids.push(pid.clone());
        let role = match role_str.as_str() {
            "owner" => PrincipalRole::Owner,
            "member" => PrincipalRole::Member,
            _ => PrincipalRole::Reader,
        };
        member_roles.push((pid, role));
    }

    let room = Room::new(room_id.clone(), &owner_principal, member_ids)
        .map_err(|_| MemoryStoreError::CorruptData("corrupt room aggregate"))?;
    let mut room_context = RoomPolicyContext::new(room, policy_version);
    for (pid, role) in member_roles {
        room_context = room_context.with_member_role(pid, role);
    }
    for bot_id in allowed_bots {
        room_context = room_context.with_allowed_bot(bot_id);
    }

    Ok(Some(LoadedRoomContext {
        room_context,
        policy_version,
    }))
}

fn deny_export(
    mode: PolicyMode,
    reason: PolicyDenialReason,
    caller: &ResolvedCaller,
    policy_revision: Revision,
    timestamp_epoch_ms: u64,
) -> MemoryStoreError {
    MemoryStoreError::Unauthorized(Box::new(PolicyDenial::new(
        reason,
        PolicyAuditRecord {
            outcome: PolicyOutcome::Deny,
            reason: Some(reason),
            mode,
            surface: ProtectedSurface::Export,
            operation: OperationKind::Export,
            principal_id: Some(caller.initiating_user_id().clone()),
            acting_bot_id: caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
            room_id: caller.bot_attribution().map(|a| a.room_id().clone()),
            originating_execution: caller
                .bot_attribution()
                .map(|a| a.originating_execution().clone()),
            object_id: None,
            destination_kind: None,
            policy_revision,
            timestamp_epoch_ms,
        },
    )))
}

fn validate_prefixed_identifier(raw: &str, field: &'static str) -> Result<(), MemoryStoreError> {
    let bytes = raw.as_bytes();
    let Some(underscore) = raw.find('_') else {
        return Err(MemoryStoreError::Validation(MemoryValidationError {
            field,
            code: "invalid_identifier",
            detail: "identifier must use a lowercase prefix separated by '_'",
        }));
    };
    let valid_len = (3..=MAX_IDENTIFIER_LEN).contains(&bytes.len());
    let valid_prefix = underscore >= 1
        && bytes[0].is_ascii_lowercase()
        && bytes[1..underscore]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let suffix = &bytes[underscore + 1..];
    let valid_suffix = !suffix.is_empty()
        && (suffix[0].is_ascii_lowercase() || suffix[0].is_ascii_digit())
        && suffix.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    if !valid_len || !valid_prefix || !valid_suffix {
        return Err(MemoryStoreError::Validation(MemoryValidationError {
            field,
            code: "invalid_identifier",
            detail: "identifier contains invalid characters or length",
        }));
    }
    Ok(())
}

fn validate_utc_timestamp(
    raw: &str,
    field: &'static str,
) -> Result<DateTime<Utc>, MemoryStoreError> {
    if !raw.ends_with('Z') {
        return Err(MemoryStoreError::Validation(MemoryValidationError {
            field,
            code: "invalid_timestamp",
            detail: "timestamp must be UTC RFC 3339 ending with Z",
        }));
    }
    let parsed = DateTime::parse_from_rfc3339(raw).map_err(|_| {
        MemoryStoreError::Validation(MemoryValidationError {
            field,
            code: "invalid_timestamp",
            detail: "timestamp must be valid UTC RFC 3339",
        })
    })?;
    Ok(parsed.with_timezone(&Utc))
}

fn format_utc(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn datetime_to_epoch_ms(dt: DateTime<Utc>) -> u64 {
    u64::try_from(dt.timestamp_millis().max(0)).unwrap_or(0)
}
